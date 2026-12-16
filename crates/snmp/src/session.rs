//! Concrete SNMP client implementations.

use std::sync::Arc;

use async_snmp::Client;
use async_trait::async_trait;
use futures::StreamExt;
use netwatch_core::{model::SnmpCredentials, oid::Oid, snmp_value::SnmpValue};

use crate::{
    client::{ManagedTransport, V3Config, DEFAULT_TIMEOUT},
    convert::{from_async_snmp_oid, from_async_snmp_value, to_async_snmp_oid},
    ops::MAX_WALK_ENTRIES,
    SnmpClient, SnmpError, VarBind,
};

pub struct AsyncSnmpSession {
    inner: Arc<Client>,
    _transport: ManagedTransport,
}

impl AsyncSnmpSession {
    fn new((client, transport): (Client, ManagedTransport)) -> Self {
        Self {
            inner: Arc::new(client),
            _transport: transport,
        }
    }

    /// Build a session from decrypted credentials. The single place in the
    /// codebase that dispatches v2c vs v3.
    pub async fn open(addr: &str, creds: &SnmpCredentials) -> Result<Self, SnmpError> {
        Self::open_inner(addr, creds, false).await
    }

    /// Scans use one attempt per request to avoid repeatedly probing silent hosts.
    pub async fn open_for_scan(addr: &str, creds: &SnmpCredentials) -> Result<Self, SnmpError> {
        Self::open_inner(addr, creds, true).await
    }

    async fn open_inner(
        addr: &str,
        creds: &SnmpCredentials,
        single_attempt: bool,
    ) -> Result<Self, SnmpError> {
        match creds {
            SnmpCredentials::V2c { community } => {
                let client = crate::client::build_v2c(
                    addr,
                    community.as_str(),
                    DEFAULT_TIMEOUT,
                    single_attempt,
                )
                .await?;
                Ok(Self::new(client))
            }
            SnmpCredentials::V3 {
                username,
                auth_protocol,
                auth_secret,
                priv_protocol,
                priv_secret,
            } => {
                let cfg = V3Config {
                    username,
                    auth_protocol: *auth_protocol,
                    auth_secret,
                    priv_protocol: *priv_protocol,
                    priv_secret,
                    context_name: None,
                };
                let client =
                    crate::client::build_v3(addr, cfg, DEFAULT_TIMEOUT, single_attempt).await?;
                Ok(Self::new(client))
            }
        }
    }

    /// Like `open`, but every request is sent in the given SNMPv3 context
    /// (for example `vlan-221`). SNMPv2c uses `community@vlan` instead.
    pub async fn open_in_context(
        addr: &str,
        creds: &SnmpCredentials,
        context: &str,
    ) -> Result<Self, SnmpError> {
        match creds {
            SnmpCredentials::V2c { community } => {
                // Cisco selects the VLAN bridge table with community@vlan.
                let vlan = context.strip_prefix("vlan-").unwrap_or(context);
                let indexed = format!("{}@{vlan}", community.as_str());
                Self::open_v2c(addr, &indexed).await
            }
            SnmpCredentials::V3 {
                username,
                auth_protocol,
                auth_secret,
                priv_protocol,
                priv_secret,
            } => {
                let cfg = V3Config {
                    username,
                    auth_protocol: *auth_protocol,
                    auth_secret,
                    priv_protocol: *priv_protocol,
                    priv_secret,
                    context_name: Some(context),
                };
                let client = crate::client::build_v3(addr, cfg, DEFAULT_TIMEOUT, false).await?;
                Ok(Self::new(client))
            }
        }
    }
 
    /// Convenience constructor still used by integration tests.
    pub async fn open_v2c(addr: &str, community: &str) -> Result<Self, SnmpError> {
        let client = crate::client::build_v2c(addr, community, DEFAULT_TIMEOUT, false).await?;
        Ok(Self::new(client))
    }

    /// sysDescr.0 as text.
    pub async fn sys_descr(&self) -> Result<String, SnmpError> {
        let (_, v) = self.get(&sys_oid("1.3.6.1.2.1.1.1.0")).await?;
        v.as_str_lossy()
            .map(|s| s.into_owned())
            .ok_or_else(|| SnmpError::UnexpectedType("sysDescr is not a string".into()))
    }

    /// sysObjectID.0.
    pub async fn sys_object_id(&self) -> Result<Oid, SnmpError> {
        match self.get(&sys_oid("1.3.6.1.2.1.1.2.0")).await?.1 {
            SnmpValue::ObjectIdentifier(o) => Ok(o),
            other => Err(SnmpError::UnexpectedType(format!("sysObjectID: {other:?}"))),
        }
    }
}

fn sys_oid(s: &str) -> Oid {
    Oid::parse(s).expect("static OID literal is valid")
}

#[async_trait]
impl SnmpClient for AsyncSnmpSession {
    async fn get(&self, oid: &Oid) -> Result<VarBind, SnmpError> {
        let as_oid = to_async_snmp_oid(oid);
        let vb = self
            .inner
            .get(&as_oid)
            .await
            .map_err(|e| map_request_error(&e))?;
        Ok((
            from_async_snmp_oid(&vb.oid),
            from_async_snmp_value(vb.value)?,
        ))
    }

    async fn walk(&self, root: &Oid) -> Result<Vec<VarBind>, SnmpError> {
        let as_oid = to_async_snmp_oid(root);
        let mut stream = Box::pin(
            self.inner
                .walk(as_oid)
                .map_err(|e| SnmpError::Request(e.to_string()))?,
        );
        let mut out = Vec::new();
        while let Some(item) = stream.next().await {
            if out.len() >= MAX_WALK_ENTRIES {
                return Err(SnmpError::WalkTooLong(MAX_WALK_ENTRIES));
            }
            let vb = item.map_err(|e| SnmpError::Request(e.to_string()))?;
            out.push((
                from_async_snmp_oid(&vb.oid),
                from_async_snmp_value(vb.value)?,
            ));
        }
        Ok(out)
    }
}

fn map_request_error(error: &async_snmp::Error) -> SnmpError {
    match error {
        async_snmp::Error::Auth { .. } => SnmpError::Authentication,
        _ => SnmpError::Request(error.to_string()),
    }
}

/// Canned-data client. Used by tests and by `NETWATCH_FAKE_SNMP=1`.
pub struct MockSnmpClient {
    pub scalars: std::collections::HashMap<Oid, SnmpValue>,
    pub tables: Vec<(Oid, Vec<VarBind>)>,
}

#[async_trait]
impl SnmpClient for MockSnmpClient {
    async fn get(&self, oid: &Oid) -> Result<VarBind, SnmpError> {
        self.scalars
            .get(oid)
            .cloned()
            .map(|v| (oid.clone(), v))
            .ok_or_else(|| SnmpError::NotFound(oid.to_string()))
    }

    async fn walk(&self, root: &Oid) -> Result<Vec<VarBind>, SnmpError> {
        self.tables
            .iter()
            .find(|(r, _)| r == root)
            .map(|(_, v)| v.clone())
            .ok_or_else(|| SnmpError::NotFound(root.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use netwatch_core::model::{AuthProtocol, PrivProtocol};
    use std::time::Duration;

    #[test]
    fn preserves_authentication_failure() {
        let error = async_snmp::Error::Auth {
            target: "192.0.2.1:161".parse().unwrap(),
        };
        assert!(matches!(
            map_request_error(&error),
            SnmpError::Authentication
        ));
    }

    async fn assert_socket_released(session: AsyncSnmpSession) {
        let addr = session._transport.local_addr();
        assert!(std::net::UdpSocket::bind(addr).is_err());
        drop(session);
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if std::net::UdpSocket::bind(addr).is_ok() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("SNMP receiver did not release its UDP socket");
    }

    #[tokio::test]
    async fn dropping_v2_and_v3_sessions_releases_sockets() {
        let v2 = AsyncSnmpSession::open_v2c("127.0.0.1:161", "public")
            .await
            .unwrap();
        assert_socket_released(v2).await;

        let v3 = crate::client::build_v3(
            "127.0.0.1:161",
            V3Config {
                username: "test",
                auth_protocol: AuthProtocol::Sha1,
                auth_secret: b"test-auth-password",
                priv_protocol: PrivProtocol::Aes128,
                priv_secret: b"test-priv-password",
                context_name: Some("vlan-1"),
            },
            DEFAULT_TIMEOUT,
            false,
        )
        .await
        .unwrap();
        assert_socket_released(AsyncSnmpSession::new(v3)).await;
    }

    #[tokio::test]
    async fn managed_session_can_get_uptime() {
        use async_snmp::{message::CommunityMessage, pdu::PduType, value::Value};
        use tokio::net::UdpSocket;

        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let address = socket.local_addr().unwrap();
        let responder = tokio::spawn(async move {
            let mut buf = [0; 2048];
            let (len, peer) = socket.recv_from(&mut buf).await.unwrap();
            let mut message = CommunityMessage::decode(buf[..len].to_vec().into()).unwrap();
            message.pdu.pdu_type = PduType::Response;
            message.pdu.varbinds[0].value = Value::TimeTicks(123);
            socket.send_to(&message.encode(), peer).await.unwrap();
        });
        let session = AsyncSnmpSession::open_v2c(&address.to_string(), "public")
            .await
            .unwrap();
        let oid = Oid::parse("1.3.6.1.2.1.1.3.0").unwrap();
        assert_eq!(session.get(&oid).await.unwrap(), (oid, SnmpValue::TimeTicks(123)));
        responder.await.unwrap();
        assert_socket_released(session).await;
    }
}
