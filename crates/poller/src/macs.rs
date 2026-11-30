//! MAC addresses per switch port, read from every VLAN's bridge table.
//!
//! Runs every 15 minutes per device, separately from metric polling.
//! Cisco keeps one bridge table (and bridge-port map) per VLAN, so each VLAN is read
//! with its own SNMPv3 context (`vlan-<n>`) or `community@<n>` for SNMPv2c. Only learned entries are kept. The switch's own
//! addresses and multicast/broadcast addresses are dropped.
//!
//! A VLAN that cannot be read keeps its previous rows. The other VLANs update normally.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use anyhow::{bail, Result};
use sqlx::PgPool;
use tokio::sync::watch;
use tracing::{info, warn};

use netwatch_core::{model::SnmpCredentials, oid::Oid, snmp_value::SnmpValue};
use netwatch_crypto::SecretKey;
use netwatch_db::{credentials, mac_table};
use netwatch_snmp::{AsyncSnmpSession, SnmpClient, VarBind};

const INTERVAL: Duration = Duration::from_secs(900);

/// vmVlan: VLAN of each port, indexed by ifIndex (Cisco).
const OID_VM_VLAN: &str = "1.3.6.1.4.1.9.9.68.1.2.2.1.2";
/// dot1dBasePortIfIndex: ifIndex of each bridge port.
const OID_BASE_PORT: &str = "1.3.6.1.2.1.17.1.4.1.2";
/// dot1dTpFdbPort: bridge port of each MAC, indexed by the 6 MAC octets.
const OID_FDB_PORT: &str = "1.3.6.1.2.1.17.4.3.1.2";
/// dot1dTpFdbStatus: 3 = learned, 4 = the switch's own address.
const OID_FDB_STATUS: &str = "1.3.6.1.2.1.17.4.3.1.3";
/// ifPhysAddress: the switch's own interface addresses.
const OID_IF_PHYS: &str = "1.3.6.1.2.1.2.2.1.6";
const FDB_LEARNED: i64 = 3;
/// dot1dBaseBridgeAddress.0: the bridge's own base address.
const OID_BRIDGE_ADDR: &str = "1.3.6.1.2.1.17.1.1";
/// dot1qTpFdbPort / dot1qTpFdbStatus are indexed by FDB ID, not VLAN ID.
const OID_QFDB_PORT: &str = "1.3.6.1.2.1.17.7.1.2.2.1.2";
const OID_QFDB_STATUS: &str = "1.3.6.1.2.1.17.7.1.2.2.1.3";
const OID_QVLAN_FDB: &str = "1.3.6.1.2.1.17.7.1.4.2.1.3";
const OID_QVLAN_STATIC_NAME: &str = "1.3.6.1.2.1.17.7.1.4.3.1.1";

/// Runs until shutdown, or until the device is disabled or removed.
pub async fn run(
    pool: PgPool,
    device_id: i64,
    mgmt_ip: String,
    key: SecretKey,
    mut shutdown: watch::Receiver<bool>,
) {
    let mut ticker = tokio::time::interval(INTERVAL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            _ = shutdown.changed() => return,
            _ = ticker.tick() => {
                match collect_once(&pool, device_id, &mgmt_ip, &key).await {
                    Ok(Some(count)) => info!(device_id, macs = count, "MAC table updated"),
                    Ok(None) => return,
                    Err(e) => warn!(device_id, error = %e, "MAC collection failed"),
                }
            }
        }
    }
}

/// One collection cycle. Returns None when the device is disabled or removed.
async fn collect_once(
    pool: &PgPool,
    device_id: i64,
    mgmt_ip: &str,
    key: &SecretKey,
) -> Result<Option<usize>> {
    let enabled: Option<bool> = sqlx::query_scalar("SELECT enabled FROM devices WHERE id = $1")
        .bind(device_id)
        .fetch_optional(pool)
        .await?;
    if enabled != Some(true) {
        return Ok(None);
    }

    let creds = credentials::load_decrypted(pool, device_id, key).await?;
    let addr = format!("{mgmt_ip}:161");
    let base = AsyncSnmpSession::open(&addr, &creds).await?;

    let mut own: HashSet<String> = walk(&base, OID_IF_PHYS)
        .await?
        .into_iter()
        .filter_map(|(_, value)| match value {
            SnmpValue::OctetString(bytes) if bytes.len() == 6 => Some(format_mac(&bytes)),
            _ => None,
        })
        .collect();
    if let Ok(values) = walk(&base, OID_BRIDGE_ADDR).await {
        own.extend(values.into_iter().filter_map(|(_, value)| match value {
            SnmpValue::OctetString(bytes) if bytes.len() == 6 => Some(format_mac(&bytes)),
            _ => None,
        }));
    }
    let own_list: Vec<String> = own.iter().cloned().collect();
    if let Err(e) = mac_table::replace_device_macs(pool, device_id, &own_list).await {
        warn!(device_id, error = %e, "could not store device's own MAC addresses");
    }

    let base_bridge_to_if = bridge_ports(&base).await.unwrap_or_else(|e| {
        warn!(device_id, error = %e, "default bridge port map unavailable");
        HashMap::new()
    });
    let vlan_fdb = match vlan_fdb_ids(&base).await {
        Ok(ids) => ids,
        Err(e) => {
            warn!(device_id, error = %e, "VLAN forwarding database mapping unavailable");
            HashMap::new()
        }
    };
    let qbridge = match collect_qbridge(&base, &own, &base_bridge_to_if, &vlan_fdb).await {
        Ok(entries) => entries,
        Err(e) => {
            warn!(device_id, error = %e, "Q-BRIDGE forwarding table unavailable");
            Vec::new()
        }
    };

    let vm_vlans = walk(&base, OID_VM_VLAN).await.unwrap_or_else(|e| {
        warn!(device_id, error = %e, "access port VLAN discovery unavailable");
        Vec::new()
    });
    let static_vlans = walk(&base, OID_QVLAN_STATIC_NAME).await.unwrap_or_else(|e| {
        warn!(device_id, error = %e, "static VLAN discovery unavailable");
        Vec::new()
    });
    let mut vlans: Vec<u32> = vm_vlans
        .into_iter()
        .filter_map(|(_, value)| value.as_u64().map(|n| n as u32))
        .chain(static_vlans.into_iter().filter_map(|(oid, _)| oid.last()))
        .chain(vlan_fdb.keys().copied())
        .chain(qbridge.iter().map(|(_, vlan, _)| *vlan))
        .filter(|n| (1..=4094).contains(n) && !(1002..=1005).contains(n))
        .collect();
    vlans.sort_unstable();
    vlans.dedup();
    if vlans.is_empty() {
        bail!("switch reports no VLANs; keeping existing MAC rows");
    }

    let if_to_id: HashMap<u32, i64> = sqlx::query_as::<_, (i64, i32)>(
        "SELECT id, if_index FROM interfaces WHERE device_id = $1 AND removed_at IS NULL",
    )
    .bind(device_id)
    .fetch_all(pool)
    .await?
    .into_iter()
    .filter_map(|(id, index)| Some((u32::try_from(index).ok()?, id)))
    .collect();

    let mut seen = HashSet::new();
    let mut rows: Vec<(i64, String, i32)> = Vec::new();
    let mut refreshed: Vec<i32> = Vec::new();
    for vlan in &vlans {
        match collect_vlan(&addr, &creds, *vlan, &own, &if_to_id, &base_bridge_to_if).await {
            Ok(found) => {
                info!(device_id, vlan = *vlan, macs = found.len(), "VLAN bridge table read");
                refreshed.push(*vlan as i32);
                for (iface, mac) in found {
                    if seen.insert(mac.clone()) {
                        rows.push((iface, mac, *vlan as i32));
                    }
                }
            }
            Err(e) => warn!(
                device_id,
                vlan = *vlan,
                error = %e,
                "MAC read failed for VLAN; keeping its previous rows"
            ),
        }
    }

    for (if_index, vlan, mac) in qbridge {
        let Some(iface) = if_to_id.get(&if_index) else { continue };
        if seen.insert(mac.clone()) {
            rows.push((*iface, mac, vlan as i32));
        }
    }

    if refreshed.is_empty() && rows.is_empty() {
        bail!("no VLAN could be read; keeping existing MAC rows");
    }

    mac_table::replace_vlans(pool, device_id, &refreshed, &rows).await?;
    Ok(Some(rows.len()))
}

/// Reads one VLAN's bridge table through its SNMPv3 context.
async fn collect_vlan(
    addr: &str,
    creds: &SnmpCredentials,
    vlan: u32,
    own: &HashSet<String>,
    if_to_id: &HashMap<u32, i64>,
    base_bridge_to_if: &HashMap<u32, u32>,
) -> Result<Vec<(i64, String)>> {
    let ctx = AsyncSnmpSession::open_in_context(addr, creds, &format!("vlan-{vlan}")).await?;
    collect_vlan_table(&ctx, vlan, own, if_to_id, base_bridge_to_if).await
}

async fn collect_vlan_table<C: SnmpClient + ?Sized>(
    ctx: &C,
    vlan: u32,
    own: &HashSet<String>,
    if_to_id: &HashMap<u32, i64>,
    base_bridge_to_if: &HashMap<u32, u32>,
) -> Result<Vec<(i64, String)>> {
    // Prefer VLAN-specific mappings; the default map fills missing entries.
    let mut bridge_to_if = base_bridge_to_if.clone();
    if let Ok(context_map) = bridge_ports(ctx).await {
        bridge_to_if.extend(context_map);
    }
    let mut unmapped = 0usize;

    let status: HashMap<String, i64> = walk(ctx, OID_FDB_STATUS)
        .await?
        .into_iter()
        .filter_map(|(oid, value)| Some((mac_from_index(&oid)?, value.as_u64()? as i64)))
        .collect();

    let mut out = Vec::new();
    for (oid, value) in walk(ctx, OID_FDB_PORT).await? {
        let Some(mac) = mac_from_index(&oid) else { continue };
        if !status.contains_key(&mac) {
            bail!("missing forwarding status for MAC in VLAN {vlan}");
        }
        if status.get(&mac) != Some(&FDB_LEARNED) {
            continue;
        }
        if own.contains(&mac) || is_multicast(&mac) {
            continue;
        }
        let Some(bridge_port) = value.as_u64() else { continue };
        let Some(if_index) = bridge_to_if.get(&(bridge_port as u32)) else {
            unmapped += 1;
            continue;
        };
        let Some(iface) = if_to_id.get(if_index) else {
            unmapped += 1;
            continue;
        };
        out.push((*iface, mac));
    }
    if unmapped > 0 {
        bail!("{unmapped} MAC entries in VLAN {vlan} have no interface mapping");
    }
    Ok(out)
}

async fn bridge_ports<C: SnmpClient + ?Sized>(client: &C) -> Result<HashMap<u32, u32>> {
    Ok(walk(client, OID_BASE_PORT)
        .await?
        .into_iter()
        .filter_map(|(oid, value)| Some((oid.last()?, value.as_u64()? as u32)))
        .collect())
}

/// Maps VLAN IDs to forwarding database IDs from the latest current-table row.
async fn vlan_fdb_ids<C: SnmpClient + ?Sized>(client: &C) -> Result<HashMap<u32, u32>> {
    let root = Oid::parse(OID_QVLAN_FDB).expect("static OID");
    let mut latest = HashMap::<u32, (u32, u32)>::new();
    for (oid, value) in walk(client, OID_QVLAN_FDB).await? {
        if oid.0.len() != root.0.len() + 2 {
            continue;
        }
        let time = oid.0[root.0.len()];
        let vlan = oid.0[root.0.len() + 1];
        let Some(fdb) = value.as_u64().and_then(|n| u32::try_from(n).ok()) else { continue };
        if (1..=4094).contains(&vlan)
            && latest.get(&vlan).is_none_or(|(old_time, _)| time > *old_time)
        {
            latest.insert(vlan, (time, fdb));
        }
    }
    Ok(latest.into_iter().map(|(vlan, (_, fdb))| (vlan, fdb)).collect())
}

/// Learned entries from the Q-BRIDGE forwarding table as (ifIndex, vlan, mac).
async fn collect_qbridge<C: SnmpClient + ?Sized>(
    client: &C,
    own: &HashSet<String>,
    bridge_to_if: &HashMap<u32, u32>,
    vlan_fdb: &HashMap<u32, u32>,
) -> Result<Vec<(u32, u32, String)>> {
    let key = |oid: &Oid| {
        let n = oid.0.len();
        (n >= 7).then(|| (oid.0[n - 7], mac_from_index(oid)))
    };
    let status = walk(client, OID_QFDB_STATUS).await?;
    let status: HashMap<(u32, String), i64> = status
        .into_iter()
        .filter_map(|(oid, value)| {
            let (vlan, mac) = key(&oid)?;
            Some(((vlan, mac?), value.as_u64()? as i64))
        })
        .collect();
    let ports = walk(client, OID_QFDB_PORT).await?;
    let mut out = Vec::new();
    for (oid, value) in ports {
        let Some((fdb, Some(mac))) = key(&oid) else { continue };
        if status.get(&(fdb, mac.clone())) != Some(&FDB_LEARNED)
            || own.contains(&mac)
            || is_multicast(&mac)
        {
            continue;
        }
        let Some(port) = value.as_u64() else { continue };
        if let Some(if_index) = bridge_to_if.get(&(port as u32)) {
            for (&vlan, _) in vlan_fdb.iter().filter(|(_, id)| **id == fdb) {
                out.push((*if_index, vlan, mac.clone()));
            }
        }
    }
    Ok(out)
}

async fn walk<C: SnmpClient + ?Sized>(client: &C, root: &str) -> Result<Vec<VarBind>> {
    let root = Oid::parse(root).map_err(|e| anyhow::anyhow!("bad OID {root}: {e}"))?;
    Ok(client.walk(&root).await?)
}

/// The last six sub-identifiers of a forwarding-table index are the MAC octets.
fn mac_from_index(oid: &Oid) -> Option<String> {
    let n = oid.0.len();
    if n < 6 {
        return None;
    }
    let mut octets = [0u8; 6];
    for (slot, sub) in octets.iter_mut().zip(&oid.0[n - 6..]) {
        *slot = u8::try_from(*sub).ok()?;
    }
    Some(format_mac(&octets))
}

fn format_mac(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .join(":")
}

/// Multicast and broadcast addresses have the lowest bit of the first octet set.
fn is_multicast(mac: &str) -> bool {
    mac.split(':')
        .next()
        .and_then(|first| u8::from_str_radix(first, 16).ok())
        .is_some_and(|b| b & 1 == 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use netwatch_snmp::MockSnmpClient;

    fn oid(value: &str) -> Oid {
        Oid::parse(value).unwrap()
    }

    #[tokio::test]
    async fn qbridge_maps_fdb_ids_to_vlans_including_access_ports() {
        let client = MockSnmpClient {
            scalars: HashMap::new(),
            tables: vec![
                (oid(OID_QVLAN_FDB), vec![
                    (oid(&format!("{OID_QVLAN_FDB}.1.20")), SnmpValue::Integer(50)),
                    (oid(&format!("{OID_QVLAN_FDB}.2.20")), SnmpValue::Integer(100)),
                    (oid(&format!("{OID_QVLAN_FDB}.2.30")), SnmpValue::Integer(200)),
                ]),
                (oid(OID_QFDB_STATUS), vec![
                    (oid(&format!("{OID_QFDB_STATUS}.100.0.17.34.51.68.85")), SnmpValue::Integer(3)),
                    (oid(&format!("{OID_QFDB_STATUS}.200.0.17.34.51.68.102")), SnmpValue::Integer(3)),
                ]),
                (oid(OID_QFDB_PORT), vec![
                    (oid(&format!("{OID_QFDB_PORT}.100.0.17.34.51.68.85")), SnmpValue::Integer(7)),
                    (oid(&format!("{OID_QFDB_PORT}.200.0.17.34.51.68.102")), SnmpValue::Integer(8)),
                ]),
            ],
        };
        let ids = vlan_fdb_ids(&client).await.unwrap();
        let entries = collect_qbridge(&client, &HashSet::new(), &HashMap::from([(7, 107), (8, 108)]), &ids).await.unwrap();
        assert!(entries.contains(&(107, 20, "00:11:22:33:44:55".into())));
        assert!(entries.contains(&(108, 30, "00:11:22:33:44:66".into())));
        assert_eq!(entries.len(), 2);
    }

    #[tokio::test]
    async fn vlan_context_map_takes_precedence_and_unmapped_ports_fail() {
        let client = MockSnmpClient {
            scalars: HashMap::new(),
            tables: vec![
                (oid(OID_BASE_PORT), vec![(oid(&format!("{OID_BASE_PORT}.7")), SnmpValue::Integer(107))]),
                (oid(OID_FDB_STATUS), vec![(oid(&format!("{OID_FDB_STATUS}.0.17.34.51.68.85")), SnmpValue::Integer(3))]),
                (oid(OID_FDB_PORT), vec![(oid(&format!("{OID_FDB_PORT}.0.17.34.51.68.85")), SnmpValue::Integer(7))]),
            ],
        };
        let base = HashMap::from([(7, 999)]);
        let entries = collect_vlan_table(&client, 20, &HashSet::new(), &HashMap::from([(107, 42)]), &base).await.unwrap();
        assert_eq!(entries, vec![(42, "00:11:22:33:44:55".into())]);
        assert!(collect_vlan_table(&client, 20, &HashSet::new(), &HashMap::new(), &base).await.is_err());
    }
}
