-- Scope sales order line event idempotency constraints to include line_number
-- so a single commerce/sales.order_confirmed event with multiple lines can
-- stage every line instead of dropping lines 2..N.

ALTER TABLE supply_chain_warehouse_sales_order_lines
  DROP CONSTRAINT supply_chain_warehouse_sales_order_lines_event_unique,
  DROP CONSTRAINT supply_chain_warehouse_sales_order_lines_key_unique,
  ADD CONSTRAINT supply_chain_warehouse_sales_order_lines_event_unique
    UNIQUE (tenant_id, event_id, line_number),
  ADD CONSTRAINT supply_chain_warehouse_sales_order_lines_key_unique
    UNIQUE (tenant_id, event_key, line_number);
