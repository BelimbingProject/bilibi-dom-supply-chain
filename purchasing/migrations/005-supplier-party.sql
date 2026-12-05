-- The supplier row keeps purchasing facts. The shared record is the Core
-- organisation (or person) and the vendor relationship from the buying company.
ALTER TABLE supply_chain_purchasing_suppliers
  ADD COLUMN party_kind text,
  ADD COLUMN party_id bigint,
  ADD CONSTRAINT supply_chain_purchasing_suppliers_party_pair
    CHECK ((party_kind IS NULL) = (party_id IS NULL)),
  ADD CONSTRAINT supply_chain_purchasing_suppliers_party_kind
    CHECK (party_kind IS NULL OR party_kind IN ('company', 'person'));
CREATE UNIQUE INDEX supply_chain_purchasing_suppliers_party_idx
  ON supply_chain_purchasing_suppliers (company_id, party_kind, party_id)
  WHERE party_id IS NOT NULL;
