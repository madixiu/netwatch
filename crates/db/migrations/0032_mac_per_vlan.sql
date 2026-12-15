ALTER TABLE mac_table DROP CONSTRAINT mac_table_pkey;
ALTER TABLE mac_table ADD CONSTRAINT mac_table_device_vlan_mac_key UNIQUE (device_id, vlan, mac);
CREATE UNIQUE INDEX mac_table_legacy_mac_idx ON mac_table (device_id, mac) WHERE vlan IS NULL;
