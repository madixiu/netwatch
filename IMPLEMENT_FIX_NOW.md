# Fast Implementation Guide - Copy/Paste Ready

This guide has the EXACT code changes you need to make. No guessing!

---

## **Change 1: Access Ports - Add VLAN 1 Fallback**

**File**: `crates/poller/src/macs.rs`
**Find line**: Around 155 (search for `if vlans.is_empty()`)

### Before:
```rust
    vlans.sort_unstable();
    vlans.dedup();
    if vlans.is_empty() {
        bail!("switch reports no VLANs; keeping existing MAC rows");
    }
```

### After:
```rust
    vlans.sort_unstable();
    vlans.dedup();
    if vlans.is_empty() {
        // Fallback to VLAN 1 if no VLANs discovered via vmVlan/static VLAN
        warn!(device_id, "no VLANs discovered; using VLAN 1 fallback for MAC learning");
        vlans.push(1);
    }
```

---

## **Change 2: Web UI - Add Trunk Port Warning**

**File**: `web/src/Monitoring.jsx`
**Find line**: Around 744 (search for "MAC addresses" and "Devices seen on this port")

### Location to modify:
Look for this exact block:
```jsx
            {interfaceId && (
              <section className="card">
                <p className="eyebrow">MAC addresses</p>
                <h2 className="mt-2 text-sm font-semibold">Devices seen on this port</h2>
                <p className="mt-1 text-[10px] leading-4 text-slate-400">Learned from each VLAN on the switch. Collected approximately every 15 minutes.</p>
```

### Replace the description line with these lines:
```jsx
            {interfaceId && (
              <section className="card">
                <p className="eyebrow">MAC addresses</p>
                <h2 className="mt-2 text-sm font-semibold">Devices seen on this port</h2>
                {selectedInterface && portStates[selectedInterface.id]?.trunk === 1 && (
                  <div className="mt-2 rounded border border-amber-800 bg-amber-950/50 px-3 py-2 text-xs text-amber-200">
                    <strong>⚠️ Trunk Port:</strong> This MAC table shows all devices learned on this trunk, including devices that may not be directly connected.
                  </div>
                )}
                <p className="mt-1 text-[10px] leading-4 text-slate-400">Learned from each VLAN on the switch. Collected approximately every 15 minutes.</p>
```

---

## **Change 3 (Optional): API - Better Device Name Tracking**

**File**: `crates/api/src/monitoring.rs`
**Find line**: Around 495 (the `interface_macs` function)

Currently your query returns `device_name` from other monitored devices. This is good - no change needed!

However, if you want to add a "is_known" flag on the API level, you can enhance it. For now, the current code is sufficient.

---

## **Build & Test**

### 1. Rebuild the project:
```bash
cargo build --release -p netwatch-poller
cargo build --release -p netwatch-api
npm --prefix web run build
```

### 2. Restart services:
```bash
# In terminal 1 (stop if running):
# Kill the poller process
Ctrl+C

# Start it again:
cargo run -p netwatch-poller

# In terminal 2 (stop if running):
# Kill the API process
Ctrl+C

# Start it again:
cargo run -p netwatch-api
```

### 3. Check the web UI:
- Navigate to `http://127.0.0.1:8080`
- Select a device with access ports
- Click an access port - you should now see **MAC addresses** (if they exist)
- Click a trunk port - you should see the **⚠️ warning message**

---

## **Verify It's Working**

### For Access Ports:

1. **Check database** (if you have psql access):
```sql
SELECT interface_id, count(*) as mac_count, max(last_seen)
FROM mac_table 
WHERE device_id = YOUR_DEVICE_ID
GROUP BY interface_id
ORDER BY interface_id;
```

You should see MAC addresses per interface now!

2. **Check logs** while running:
```
device_id=5 vlan=1 macs=15 complete=true "VLAN bridge table read"
device_id=5 macs=15 "MAC table updated"
```

### For Trunk Ports:

1. **Open web UI** and select a trunk port
2. **Look for** the amber warning box with ⚠️ icon
3. **If you see it**, the fix is working! 🎉

---

## **If It Still Doesn't Work**

### Access ports still empty?

1. **Enable debug logging**:
```bash
export RUST_LOG=netwatch_poller=debug
cargo run -p netwatch-poller 2>&1 | grep -E "MAC|VLAN|device_id=[YOUR_ID]"
```

2. **Look for these messages**:
   - ✅ `"VLAN bridge table read"` with macs > 0 = **WORKS**
   - ❌ `"access port VLAN discovery unavailable"` = **VLAN discovery failed**
   - ❌ `"no VLAN could be read"` = **All VLAN reads failed**

3. **Test device manually**:
```bash
# Replace 10.1.1.1 with your device IP
# Replace 'public' with your SNMP community string

# Test 1: Can we read vmVlan (port VLAN)?
snmpget -v2c -c public 10.1.1.1 1.3.6.1.4.1.9.9.68.1.2.2.1.2.1

# Test 2: Can we read MAC table?
snmpwalk -v2c -c public 10.1.1.1 1.3.6.1.2.1.17.4.3.1.2 | head -5
```

4. **If manual SNMP works but logs show errors**:
   - Check if device needs SNMPv3 with specific contexts
   - Verify SNMP credentials in NetWatch
   - Look for firewall/ACL blocking SNMP from poller

---

## **Trunk Port Warning Not Showing?**

1. **Verify port is marked as trunk**:
   - In web UI, the port should show "Trunk" instead of "VLAN XX"
   - Check database:
   ```sql
   SELECT value FROM raw_samples s
   JOIN metrics_catalog m ON m.id = s.metric_id
   WHERE s.interface_id = YOUR_INTERFACE_ID AND m.name = 'if_trunk'
   ORDER BY s.ts DESC LIMIT 1;
   ```
   Should return: `1` (trunking) or `2` (not trunking)

2. **If not showing trunk**:
   - Device might not support `vlanTrunkPortDynamicState` OID
   - Check device documentation
   - May need vendor-specific OID in profile

---

## **Files Changed Summary**

```
Modified:
  crates/poller/src/macs.rs         (1 change)
  web/src/Monitoring.jsx            (1 change)

No changes to database or API endpoints needed!
```

---

## **Rollback (if something breaks)**

Just restore the files from git:
```bash
git checkout crates/poller/src/macs.rs
git checkout web/src/Monitoring.jsx
npm --prefix web run build
cargo build --release
```

---

## **Questions?**

Check these logs in Acode:

1. **Poller logs**: Terminal where you run `cargo run -p netwatch-poller`
2. **API logs**: Terminal where you run `cargo run -p netwatch-api`  
3. **Browser console**: F12 → Console tab (look for fetch errors)

The error messages will tell you exactly what's failing!

---

## **Next Steps (If You Want CDP)**

For better trunk port visibility showing ONLY direct neighbors:

1. Create new file: `crates/poller/src/cdp.rs`
2. Implement CDP neighbor discovery
3. Create DB migration for CDP table
4. Add API endpoint for CDP neighbors
5. Update frontend to show CDP instead of all MACs on trunk ports

This is a bigger project - ask if you need help!

---

## **Performance Notes**

The VLAN 1 fallback is lightweight:
- Only runs if normal VLAN discovery fails
- Uses same bridge table walk as normal
- No new SNMP queries added

Trunk port warning:
- Only renders on UI (no DB changes)
- Zero performance impact

Both changes are **safe and low-risk** to deploy!
