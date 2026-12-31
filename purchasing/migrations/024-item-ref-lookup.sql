-- The last order line for an item, used when a buyer picks that item and when
-- an approver compares the price with last time. Existing lines stay.
CREATE INDEX supply_chain_purchasing_order_lines_item_lookup_index
  ON supply_chain_purchasing_order_lines (tenant_id, company_id, lower(external_item_ref))
  WHERE superseded_by_amendment_id IS NULL AND external_item_ref IS NOT NULL;
