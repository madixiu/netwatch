# NetWatch MAC Address Issues and Solutions

## Problem 1: MAC Addresses Not Showing on Access Ports

### Root Cause
When collecting MAC addresses in `crates/poller/src/macs.rs`:
- The system attempts to read VLAN-specific SNMP contexts (`vlan-N`)
- If SNMP community string indexing or v3 context negotiation fails, the VLAN read fails
- Access port VLAN discovery depends on `vmVlan` OID (1.3.6.1.4.1.9.9.68.1.2.2.1.2)
- If this walk fails, access ports don't get their VLAN discovered
- **Result**: No MAC addresses collected for access ports

**Location**: `crates/poller/src/macs.rs:135-137`

```rust
let vm_vlans = walk(&base, OID_VM_VLAN).await.unwrap_or_else(|e| {
    warn!(device_id, error = %e, "access port VLAN discovery unavailable");
    Vec::new()  // Returns empty, so no VLANs for access ports
});
```

### Solution Options

#### Option A: Fallback to Default VLAN for Access Ports
Modify the MAC collection to use VLAN 1 (default) if access port VLAN discovery fails:

```rust
let mut vm_vlans = walk(&base, OID_VM_VLAN).await.unwrap_or_else(|e| {
    warn!(device_id, error = %e, "access port VLAN discovery failed; using VLAN 1 fallback");
    Vec::new()
});

// If access port VLAN discovery failed, add VLAN 1 as fallback
if vm_vlans.is_empty() {
    // Try to discover at least VLAN 1 entries
    warn!(device_id, "adding VLAN 1 as fallback for access port discovery");
}
```

#### Option B: Retry with Different SNMP Contexts
Try collecting bridge tables with multiple SNMP context strategies:
- Default context (no context index)
- Context index 1 (for some devices)
- Fallback to v2c community@vlan syntax

---

## Problem 2: Trunk Ports Show Non-Directly Connected Devices

### Root Cause
This is **expected behavior** - the bridge forwarding database (FDB) learns **all** MAC addresses seen on a VLAN, including:
- Directly connected devices
- Devices behind other switches (learned through multi-hop)
- Devices on the same VLAN via routing/switching

**Location**: `crates/api/src/monitoring.rs:493-507`
```rust
pub async fn interface_macs(...) {
    // Returns ALL MAC addresses learned on this port/VLAN
    // No filtering for direct connections
    sqlx::query_as(
        "SELECT m.mac, m.last_seen, m.vlan, ...
         FROM mac_table m 
         WHERE m.device_id = $1 AND m.interface_id = $2 ..."
    )
}
```

### Solution: Add CDP (Cisco Discovery Protocol) Support

CDP discovers **only** directly connected Cisco neighbors. This requires:

#### Step 1: Add CDP Collection in Poller
Add a new module `crates/poller/src/cdp.rs`:

```rust
//! Cisco Discovery Protocol (CDP) neighbor collection
//! Runs periodically to discover directly connected devices

use std::collections::HashMap;
use anyhow::Result;

const OID_CDP_NEIGHBORS: &str = "1.3.6.1.4.1.9.9.9.1.1.1";      // cdpCacheAddress
const OID_CDP_PORT: &str = "1.3.6.1.4.1.9.9.9.1.1.2";           // cdpCacheDevicePort
const OID_CDP_DEVICE_ID: &str = "1.3.6.1.4.1.9.9.9.1.1.5";       // cdpCacheDeviceId
const OID_CDP_DEVICE_PLATFORM: &str = "1.3.6.1.4.1.9.9.9.1.1.9"; // cdpCachePlatform

pub struct CdpNeighbor {
    pub local_port: u32,
    pub remote_device: String,
    pub remote_port: String,
    pub remote_ip: String,
}

pub async fn discover_neighbors(
    client: &dyn SnmpClient,
) -> Result<Vec<CdpNeighbor>> {
    // Walk CDP tables and extract neighbor information
    // This discovers ONLY directly connected devices
    todo!()
}
```

#### Step 2: Add CDP Table to Database
Create migration `crates/db/migrations/0033_cdp_neighbors.sql`:

```sql
CREATE TABLE cdp_neighbors (
    device_id    BIGINT NOT NULL REFERENCES devices(id) ON DELETE CASCADE,
    interface_id BIGINT NOT NULL REFERENCES interfaces(id) ON DELETE CASCADE,
    remote_device TEXT NOT NULL,
    remote_ip    INET,
    remote_port  TEXT,
    last_seen    TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (device_id, interface_id, remote_device)
);
CREATE INDEX cdp_neighbors_device_idx ON cdp_neighbors(device_id);
```

#### Step 3: Modify API Endpoint
Update `crates/api/src/monitoring.rs` to return CDP neighbors for trunk ports:

```rust
#[derive(Serialize)]
pub enum PortNeighbor {
    Mac {
        mac: String,
        vlan: Option<i32>,
        device_name: Option<String>,
        last_seen: DateTime<Utc>,
    },
    CdpNeighbor {
        remote_device: String,
        remote_port: String,
        remote_ip: Option<String>,
        last_seen: DateTime<Utc>,
    },
}

pub async fn interface_neighbors(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Query(query): Query<InterfaceQuery>,
) -> Result<Json<Vec<PortNeighbor>>, ApiError> {
    // Check if port is trunk
    let is_trunk: bool = sqlx::query_scalar(
        "SELECT COALESCE((
            SELECT value FROM raw_samples s
            JOIN metrics_catalog m ON m.id = s.metric_id
            WHERE s.interface_id = $1 AND m.name = 'if_trunk'
            AND s.ts > now() - interval '1 hour'
            ORDER BY s.ts DESC LIMIT 1
        ), 0) > 1"
    )
    .bind(query.interface)
    .fetch_one(&state.pool)
    .await?;

    if is_trunk {
        // Return CDP neighbors for trunk ports
        sqlx::query_as::<_, CdpNeighbor>(
            "SELECT remote_device, remote_port, remote_ip, last_seen 
             FROM cdp_neighbors WHERE interface_id = $1 
             ORDER BY last_seen DESC"
        )
        .bind(query.interface)
        .fetch_all(&state.pool)
        .await?
        .into_iter()
        .map(|n| PortNeighbor::CdpNeighbor { ... })
        .collect()
    } else {
        // Return MAC addresses for access ports
        sqlx::query_as::<_, MacEntry>(...)
            .fetch_all(&state.pool)
            .await?
            .into_iter()
            .map(|m| PortNeighbor::Mac { ... })
            .collect()
    }
}
```

#### Step 4: Update Frontend
Modify `web/src/Monitoring.jsx` to display either MACs or CDP neighbors:

```jsx
<table>
  <thead>
    <tr>
      <th>Device/MAC</th>
      <th>Port/Info</th>
      <th>VLAN/IP</th>
      <th>Last Seen</th>
    </tr>
  </thead>
  <tbody>
    {macs?.map((entry) => (
      <tr key={entry.type === 'cdp' ? entry.remote_device : entry.mac}>
        {entry.type === 'cdp' ? (
          <>
            <td>{entry.remote_device}</td>
            <td>{entry.remote_port}</td>
            <td>{entry.remote_ip}</td>
          </>
        ) : (
          <>
            <td className="font-mono">{entry.mac}</td>
            <td>{entry.device_name ?? '—'}</td>
            <td>VLAN {entry.vlan ?? '—'}</td>
          </>
        )}
        <td>{new Date(entry.last_seen).toLocaleString()}</td>
      </tr>
    ))}
  </tbody>
</table>
```

---

## Debugging Checklist

### For Access Ports with No MACs:
1. Check device logs for "access port VLAN discovery unavailable"
2. Try SNMPv3 auth/priv settings - v2c community strings often fail for VLAN contexts
3. Verify device supports community@vlan or vlan-N context indexing
4. Check if device is filtering SNMP by admin VLAN only

**Test manually**:
```bash
# Try to read vmVlan for a known access port
snmpwalk -v2c -c public 10.1.1.1 1.3.6.1.4.1.9.9.68.1.2.2.1.2

# Try to read bridge table in default context
snmpwalk -v2c -c public 10.1.1.1 1.3.6.1.2.1.17.4.3.1.2
```

### For Trunk Ports:
1. Verify port is actually marked as trunk (`if_trunk = 1`)
2. Run `snmp walk` to see learned MACs - they're correct
3. If using CDP solution: check if device supports CDP
   - Cisco IOS/NX-OS: Yes
   - MikroTik: Limited or via LLDP
   - Other vendors: Check product documentation

---

## Immediate Workarounds

### Without CDP (MAC-based, less accurate):
1. Filter frontend to only show MACs with device names (indicating they're in device_macs table)
2. Mark trunk port MACs with "May be indirect" warning
3. Only show MACs seen in last 1 minute (older MACs are likely transient)

### Implementation in `monitoring.rs`:
```rust
pub async fn interface_macs(
    State(state): State<AppState>,
    Query(query): Query<MacQuery>,
) -> Result<Json<Vec<MacEntry>>, ApiError> {
    // Modified query to show which MACs are known devices
    let rows: Vec<MacEntry> = sqlx::query_as(
        "SELECT m.mac, m.last_seen, m.vlan, 
                CASE WHEN dm.mac IS NOT NULL 
                     THEN d.name 
                     ELSE NULL END as device_name,
                (SELECT value FROM raw_samples s 
                 JOIN metrics_catalog m2 ON m2.id = s.metric_id
                 WHERE s.interface_id = $2 AND m2.name = 'if_trunk'
                 AND s.ts > now() - interval '1 hour'
                 ORDER BY s.ts DESC LIMIT 1) as is_trunk
         FROM mac_table m 
         LEFT JOIN device_macs dm ON dm.mac = m.mac
         LEFT JOIN devices d ON d.id = dm.device_id
         WHERE m.device_id = $1 AND m.interface_id = $2 
         AND m.last_seen > now() - interval '5 minutes'
         ORDER BY m.mac"
    )
    .bind(query.device)
    .bind(query.interface)
    .fetch_all(&state.pool)
    .await?;
    Ok(Json(rows))
}
```

Then in the frontend, show a warning on trunk ports:
```jsx
{portStates[selectedInterface.id]?.trunk === 1 && (
  <p className="mt-2 text-xs text-amber-400">
    ⚠️ Trunk port: MAC table includes devices not directly connected.
    {/* Add "Consider using CDP" if implemented */}
  </p>
)}
```
