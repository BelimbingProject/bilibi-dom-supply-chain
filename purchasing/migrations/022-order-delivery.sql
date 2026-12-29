-- An existing order has no stated delivery address. Never substitute the
-- buyer's billing address or disclose internal notes to the supplier.
ALTER TABLE supply_chain_purchasing_orders ADD COLUMN deliver_to varchar(500),
    ADD COLUMN confirmation_requested boolean NOT NULL DEFAULT false;

CREATE TRIGGER supply_chain_purchasing_order_destination
BEFORE UPDATE OF deliver_to ON supply_chain_purchasing_orders
FOR EACH ROW WHEN (OLD.status <> 'draft' AND OLD.deliver_to IS DISTINCT FROM NEW.deliver_to)
EXECUTE FUNCTION supply_chain_purchasing_refuse_change();

CREATE INDEX supply_chain_purchasing_orders_request
    ON supply_chain_purchasing_orders (tenant_id, company_id, purchase_request_id, order_number)
    WHERE purchase_request_id IS NOT NULL;
