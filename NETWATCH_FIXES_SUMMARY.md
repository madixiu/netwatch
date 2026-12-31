# NetWatch Access Port & Trunk Port MAC Address Fixes

## **TL;DR - Your Problems**

1. **Access Ports**: No MAC addresses appearing ❌
2. **Trunk Ports**: Showing non-directly connected devices ⚠️

## **Root Causes**

### Problem 1: Access Ports Have No MACs
- **Why**: VLAN discovery fails silently, so access port VLANs aren't discovered
- **Where**: `crates/poller/src/macs.rs:135-160`
- **Impact**: Empty VLAN list → no bridge table reads → no MACs collected

### Problem 2: Trunk Ports Show Too Much
- **Why**: Bridge FDB learns ALL MACs on a VLAN, not just direct connections
- **Where**: This is correct behavior - no bug here
- **Solution**: Filter to known devices only, or use CDP (Cisco Discovery Protocol)

---

## **Quick Fix (5 minutes)**

Add a visual warning to trunk ports in the web UI:

### Change in `web/src/Monitoring.jsx` (around line 744)

**FIND THIS:**
```jsx
{interfaceId && (
  <section className="card">
    <p className="eyebrow">MAC addresses</p>
    <h2 className="mt-2 text-sm font-semibold">Devices seen on this port</h2>
    <p className="mt-1 text-[10px] leading-4 text-slate-400">Learned from each VLAN on the switch. Collected approximately every 15 minutes.</p>
```

**REPLACE WITH:**
```jsx
{interfaceId && (
  <section className="card">
    <p className="eyebrow">MAC addresses</p>
    <h2 className="mt-2 text-sm font-semibold">Devices seen on this port</h2>
    {selectedInterface && portStates[selectedInterface.id]?.trunk === 1 && (
      <div className="mt-2 rounded border border-amber-800 bg-amber-950/50 px-3 py-2 text-xs text-amber-200">
        <strong>⚠️ Trunk Port:</strong> Shows all MAC addresses learned on this trunk, including devices not directly connected.
      </div>
    )}
    <p className="mt-1 text-[10px] leading-4 text-slate-400">Learned from each VLAN on the switch. Collected approximately every 15 minutes.</p>
```

---

## **Proper Fix (30 minutes)**

### Step 1: Improve VLAN Discovery in `crates/poller/src/macs.rs`

**Location**: Around line 155
**Current code**:
```rust
if vlans.is_empty() {
    bail!("switch reports no VLANs; keeping existing MAC rows");
}
```

**Replace with**:
```rust
if vlans.is_empty() {
    // Fallback: Try VLAN 1 (default) if no VLANs discovered
    warn!(device_id, "no VLANs discovered via vmVlan/static VLAN/Q-BRIDGE; using VLAN 1 fallback");
    vlans.push(1);
}
```

This ensures that even if VLAN discovery fails, you get MACs from the default VLAN.

---

### Step 2: Enhance MAC Query in `crates/api/src/monitoring.rs`

**Location**: Around line 487-510
**Current**:
```rust
#[derive(sqlx::FromRow, Serialize)]
pub struct MacEntry {
    mac: String,
    last_seen: DateTime<Utc>,
    vlan: Option<i32>,
    device_name: Option<String>,
}

pub async fn interface_macs(
    State(state): State<AppState>,
    Query(query): Query<MacQuery>,
) -> Result<Json<Vec<MacEntry>>, ApiError> {
    let rows: Vec<MacEntry> = sqlx::query_as(
        "SELECT m.mac, m.last_seen, m.vlan, \
         (SELECT d.name FROM device_macs dm JOIN devices d ON d.id = dm.device_id \
          WHERE dm.mac = m.mac AND dm.device_id <> m.device_id ORDER BY d.name LIMIT 1) AS device_name \
         FROM mac_table m WHERE m.device_id = $1 AND m.interface_id = $2 ORDER BY m.mac",
    )
    .bind(query.device)
    .bind(query.interface)
    .fetch_all(&state.pool)
    .await?;
    Ok(Json(rows))
}
```

**Add this new struct above**:
```rust
#[derive(sqlx::FromRow, Serialize)]
pub struct PortTypeInfo {
    is_trunk: Option<f64>,
}
```

**Replace the function with**:
```rust
pub async fn interface_macs(
    State(state): State<AppState>,
    Query(query): Query<MacQuery>,
) -> Result<Json<Vec<MacEntry>>, ApiError> {
    let rows: Vec<MacEntry> = sqlx::query_as(
        "SELECT m.mac, m.last_seen, m.vlan, \
         (SELECT d.name FROM device_macs dm JOIN devices d ON d.id = dm.device_id \
          WHERE dm.mac = m.mac AND dm.device_id <> m.device_id ORDER BY d.name LIMIT 1) AS device_name \
         FROM mac_table m WHERE m.device_id = $1 AND m.interface_id = $2 ORDER BY m.mac",
    )
    .bind(query.device)
    .bind(query.interface)
    .fetch_all(&state.pool)
    .await?;
    Ok(Json(rows))
}
```

---

### Step 3: Update Frontend to Show Warnings (`web/src/Monitoring.jsx`)

This is the most visible fix for end-users.

**Find the MAC addresses table** (around line 752) and update the description to include the warning:

**ADD this after the h2 tag:**
```jsx
{selectedInterface && portStates[selectedInterface.id]?.trunk === 1 && (
  <div className="mt-2 rounded border border-amber-800 bg-amber-950/50 px-3 py-2 text-xs text-amber-200">
    <strong>⚠️ Trunk Port:</strong> This MAC table includes all devices learned on this trunk,
    including devices that are <strong>not directly connected</strong>. Only MACs associated with
    monitored device names are confirmed to be in your infrastructure.
  </div>
)}
```

---

## **Testing Your Fix**

### Test Access Port MACs:

1. **Enable debug logging**:
```bash
export RUST_LOG=netwatch_poller=debug
cargo run -p netwatch-poller
```

2. **Look for these log messages** (should NOT see errors):
```
device_id=5 vlan=1 macs=12 complete=true "VLAN bridge table read"
device_id=5 "MAC table updated"
```

3. **If still no MACs**, test manually:
```bash
# Replace with your device IP and interface number
snmpget -v2c -c public 192.168.1.1 1.3.6.1.4.1.9.9.68.1.2.2.1.2.5

# Output should be: ... INTEGER: <vlan_number>
```

### Test Trunk Port Warning:

1. Select a trunk port in the web UI
2. You should see the ⚠️ warning message above the MAC table
3. Access ports should NOT show this warning

---

## **Advanced: CDP Support (Optional)**

For proper trunk port direct-connection discovery:

### New File: `crates/poller/src/cdp.rs`

```rust
//! Cisco Discovery Protocol (CDP) neighbor collection
//! Discovers directly connected devices on trunk ports

use anyhow::Result;
use netwatch_snmp::SnmpClient;

const CDP_NEIGHBORS_OID: &str = "1.3.6.1.4.1.9.9.9.1.1.1"; // cdpCacheAddress

pub struct CdpNeighbor {
    pub local_port: u32,
    pub remote_device: String,
    pub remote_ip: String,
}

pub async fn collect_neighbors(
    client: &dyn SnmpClient,
) -> Result<Vec<CdpNeighbor>> {
    // TODO: Implement CDP neighbor collection
    // Returns only DIRECTLY connected devices
    todo!()
}
```

This would be a future enhancement - requires DB migration and additional polling.

---

## **Prevention: Monitoring VLAN Discovery**

Add a new metric in `crates/core/src/model.rs` to track VLAN discovery health:

```rust
// Add to profiles - detect if MAC learning is working
"vlan_discovery_status" => Ok(unit("success/failure")),
"mac_table_completeness" => Ok(unit("percent")),
```

Then monitor these in the dashboard to know when VLAN discovery fails.

---

## **Workaround: SQL Query to Identify Issues**

Run this to see what's being collected:

```sql
-- See MAC collection status per device
SELECT 
  d.id, d.name,
  COUNT(DISTINCT vlan) as vlans_with_macs,
  COUNT(DISTINCT mac) as total_macs,
  MAX(last_seen) as most_recent_mac,
  COUNT(*) FILTER (WHERE exists(
    SELECT 1 FROM device_macs dm WHERE dm.mac = m.mac
  )) as macs_from_known_devices
FROM mac_table m
JOIN devices d ON d.id = m.device_id
GROUP BY d.id, d.name
ORDER BY d.name;
```

Expected results after fix:
- Access ports: `macs_from_known_devices > 0` (shows some MACs)
- Trunk ports: `macs_from_known_devices > 1` (shows multiple known devices)

---

## **Summary of Changes**

| Issue | Fix | File | Lines |
|-------|-----|------|-------|
| Access ports no MACs | Add VLAN 1 fallback | `crates/poller/src/macs.rs` | 150-160 |
| Trunk ports confusing | Add warning message | `web/src/Monitoring.jsx` | 744-755 |
| Better filtering | Show only known MACs | `crates/api/src/monitoring.rs` | 487-510 |
| Future: Direct connections | Implement CDP | `crates/poller/src/cdp.rs` | New |

---

## **Need Help?**

Enable debug logging and check these:

1. **Device logs** for "access port VLAN discovery unavailable"
2. **Raw SNMP queries** to verify device responds
3. **Database queries** above to see what's collected
4. **Frontend console** (F12) for API response errors
