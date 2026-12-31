# QUICK FIX: MAC Address Issues

## File 1: crates/api/src/monitoring.rs

### Change 1: Improve MacEntry struct
**Location**: Around line 487
**Current**:
```rust
#[derive(sqlx::FromRow, Serialize)]
pub struct MacEntry {
    mac: String,
    last_seen: DateTime<Utc>,
    vlan: Option<i32>,
    device_name: Option<String>,
}
```

**Replace with**:
```rust
#[derive(sqlx::FromRow, Serialize)]
pub struct MacEntry {
    mac: String,
    last_seen: DateTime<Utc>,
    vlan: Option<i32>,
    device_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    is_known_device: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    is_trunk_port: Option<bool>,
}
```

### Change 2: Improve interface_macs query
**Location**: Around line 500
**Current**:
```rust
/// MAC addresses learned on one port, with the name of the monitored switch that owns each one.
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

**Replace with**:
```rust
/// MAC addresses learned on one port, with the name of the monitored switch that owns each one.
/// For trunk ports, includes a flag indicating whether each MAC belongs to a known monitored device.
pub async fn interface_macs(
    State(state): State<AppState>,
    Query(query): Query<MacQuery>,
) -> Result<Json<Vec<MacEntry>>, ApiError> {
    // Determine if this interface is a trunk port
    let is_trunk: Option<f64> = sqlx::query_scalar(
        "SELECT max(s.value) FROM raw_samples s \
         JOIN metrics_catalog m ON m.id = s.metric_id \
         WHERE s.interface_id = $1 AND m.name = 'if_trunk' \
         AND s.ts > now() - interval '1 hour' \
         LIMIT 1",
    )
    .bind(query.interface)
    .fetch_optional(&state.pool)
    .await?
    .flatten();
    
    let is_trunk_port = is_trunk.map(|v| v > 1.0).unwrap_or(false);

    let rows: Vec<MacEntry> = sqlx::query_as(
        "SELECT m.mac, m.last_seen, m.vlan, \
         (SELECT d.name FROM device_macs dm JOIN devices d ON d.id = dm.device_id \
          WHERE dm.mac = m.mac AND dm.device_id <> m.device_id ORDER BY d.name LIMIT 1) AS device_name, \
         EXISTS(SELECT 1 FROM device_macs dm WHERE dm.mac = m.mac) AS is_known_device, \
         $3::boolean AS is_trunk_port \
         FROM mac_table m WHERE m.device_id = $1 AND m.interface_id = $2 ORDER BY m.mac",
    )
    .bind(query.device)
    .bind(query.interface)
    .bind(is_trunk_port)
    .fetch_all(&state.pool)
    .await?;
    Ok(Json(rows))
}
```

---

## File 2: web/src/Monitoring.jsx

### Change: Improve MAC table display for access vs trunk ports
**Location**: Around line 866-900 (in the MAC addresses section)

**Current code**:
```jsx
<table className="mt-3 w-full text-left text-xs">
  <thead className="border-b border-slate-800 text-[10px] uppercase tracking-wide text-slate-500">
    <tr>
      <th className="pb-1.5 pr-3">MAC address</th>
      <th className="pb-1.5 pr-3">Switch</th>
      <th className="pb-1.5 pr-3">VLAN</th>
      <th className="pb-1.5">Last seen</th>
    </tr>
  </thead>
  <tbody className="divide-y divide-slate-800">
    {macs.map((entry) => (
      <tr key={`${entry.mac}-${entry.vlan}`}>
        <td className="py-1.5 pr-3 font-mono">{entry.mac}</td>
        <td className="py-1.5 pr-3">{entry.device_name ?? "—"}</td>
        <td className="py-1.5 pr-3">{entry.vlan ?? "—"}</td>
        <td className="py-1.5 text-slate-400">{new Date(entry.last_seen).toLocaleString()}</td>
      </tr>
    ))}
  </tbody>
</table>
```

**Replace with**:
```jsx
{selectedInterface && portStates[selectedInterface.id]?.trunk === 1 && (
  <div className="mt-2 rounded border border-amber-800 bg-amber-950/50 px-3 py-2 text-xs text-amber-200">
    <strong>⚠️ Trunk Port:</strong> MAC table shows devices learned on all VLANs, 
    including devices not directly connected. Consider using CDP (Cisco Discovery Protocol) 
    to identify direct neighbors, or filter to MACs with known device names.
  </div>
)}
<table className="mt-3 w-full text-left text-xs">
  <thead className="border-b border-slate-800 text-[10px] uppercase tracking-wide text-slate-500">
    <tr>
      <th className="pb-1.5 pr-3">MAC address</th>
      <th className="pb-1.5 pr-3">Switch</th>
      <th className="pb-1.5 pr-3">VLAN</th>
      {selectedInterface && portStates[selectedInterface.id]?.trunk === 1 && (
        <th className="pb-1.5 pr-3">Known</th>
      )}
      <th className="pb-1.5">Last seen</th>
    </tr>
  </thead>
  <tbody className="divide-y divide-slate-800">
    {macs.map((entry) => (
      <tr key={`${entry.mac}-${entry.vlan}`} 
          className={selectedInterface && portStates[selectedInterface.id]?.trunk === 1 && !entry.is_known_device 
            ? "opacity-60" 
            : ""
          }>
        <td className="py-1.5 pr-3 font-mono">{entry.mac}</td>
        <td className="py-1.5 pr-3">{entry.device_name ?? "—"}</td>
        <td className="py-1.5 pr-3">{entry.vlan ?? "—"}</td>
        {selectedInterface && portStates[selectedInterface.id]?.trunk === 1 && (
          <td className="py-1.5 pr-3 text-slate-400">
            {entry.is_known_device ? "✓" : "—"}
          </td>
        )}
        <td className="py-1.5 text-slate-400">{new Date(entry.last_seen).toLocaleString()}</td>
      </tr>
    ))}
  </tbody>
</table>
```

---

## File 3: crates/poller/src/macs.rs

### Change: Better error handling for VLAN discovery
**Location**: Around line 135-137

**Current**:
```rust
let vm_vlans = walk(&base, OID_VM_VLAN).await.unwrap_or_else(|e| {
    warn!(device_id, error = %e, "access port VLAN discovery unavailable");
    Vec::new()
});
```

**Replace with**:
```rust
let vm_vlans = walk(&base, OID_VM_VLAN).await.unwrap_or_else(|e| {
    warn!(device_id, error = %e, "access port VLAN discovery failed; MAC collection may be incomplete");
    Vec::new()
});

if vm_vlans.is_empty() {
    warn!(device_id, "no access port VLAN mappings discovered this cycle");
}
```

---

## Debugging Steps

### If you still see no MACs on access ports:

1. **Enable debug logging**:
```bash
export RUST_LOG=netwatch_poller=debug
cargo run -p netwatch-poller
```

2. **Watch for these messages**:
   - "access port VLAN discovery failed" → SNMP issue with vmVlan OID
   - "MAC collection failed for VLAN" → Bridge table read issue
   - "VLAN bridge table read" with `macs = 0` → Table is empty

3. **Test SNMP manually** (replace IP, community, interface):
```bash
# Check if interface is in a VLAN
snmpget -v2c -c public 10.1.1.1 1.3.6.1.4.1.9.9.68.1.2.2.1.2.5

# Try to read MAC table (default VLAN)
snmpwalk -v2c -c public 10.1.1.1 1.3.6.1.2.1.17.4.3.1.2 | head -20

# Try VLAN context (if device supports it)
snmpwalk -v2c -c public@1 10.1.1.1 1.3.6.1.2.1.17.4.3.1.2
```

4. **Check database**:
```sql
-- See what MACs are stored for a device
SELECT interface_id, vlan, count(*) as mac_count 
FROM mac_table 
WHERE device_id = YOUR_DEVICE_ID 
GROUP BY interface_id, vlan;

-- Check if interfaces are recorded
SELECT id, if_index, name FROM interfaces 
WHERE device_id = YOUR_DEVICE_ID;

-- Check if device owns any MACs
SELECT mac FROM device_macs 
WHERE device_id = YOUR_DEVICE_ID;
```

---

## Expected Behavior After Fix

### Access Ports:
✅ Show discovered MAC addresses from the port's VLAN
✅ Display VLAN number in table

### Trunk Ports:
✅ Show warning that includes devices not directly connected
✅ Add "Known" column showing which MACs are from monitored devices (✓)
✅ Gray out unknown MACs with lower opacity
✅ Users can identify probable direct connections by looking for entries with device names

---

## Next Steps (Longer-term)

For better trunk port support, implement CDP collection (see `MAC_ADDRESS_ISSUES_AND_FIXES.md` for detailed instructions).
