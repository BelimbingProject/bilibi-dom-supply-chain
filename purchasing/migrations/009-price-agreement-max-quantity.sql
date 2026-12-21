-- Purchasing 009: an optional upper quantity on a price agreement.
--
-- The price applies from `min_quantity` up to, but not including,
-- `max_quantity`. NULL means no ceiling, which is how every existing row
-- stays. A ceiling must be above the minimum quantity.

ALTER TABLE supply_chain_purchasing_price_agreements
  ADD COLUMN max_quantity numeric(20, 4),
  ADD CONSTRAINT supply_chain_purchasing_price_agreements_max_quantity
    CHECK (max_quantity IS NULL OR max_quantity > min_quantity);

-- The paged list reads one supplier's agreements in this order.
CREATE INDEX supply_chain_purchasing_price_agreements_order
  ON supply_chain_purchasing_price_agreements
  (tenant_id, company_id, supplier_id, external_item_ref, currency_code, min_quantity, effective_on DESC, id);
