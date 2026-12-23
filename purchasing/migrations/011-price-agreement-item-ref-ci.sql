-- Purchasing 011: case-insensitive item reference lookup on price agreements.
--
-- Price lookup and overlap checks match `external_item_ref` without regard to
-- letter case, so typing `bolt-m8` finds an agreement saved for `BOLT-M8`.
-- Stored references keep their original casing.

CREATE INDEX supply_chain_purchasing_price_agreements_lookup_ci
  ON supply_chain_purchasing_price_agreements
  (tenant_id, company_id, supplier_id, currency_code, lower(external_item_ref));
