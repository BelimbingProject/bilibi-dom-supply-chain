-- Purchasing 012: opening orders. A company moving from another system
-- records orders that finished before it started here, so their goods receipts
-- have an order to name. Every existing order keeps `opening = false`.

ALTER TABLE supply_chain_purchasing_orders
  ADD COLUMN opening boolean NOT NULL DEFAULT false,
  ADD COLUMN opening_reference varchar(100),
  ADD CONSTRAINT supply_chain_purchasing_orders_opening_reference
    CHECK (opening = (opening_reference IS NOT NULL));

-- A rerun with the same reference cannot record the order twice.
CREATE UNIQUE INDEX supply_chain_purchasing_orders_opening_reference_unique
  ON supply_chain_purchasing_orders (company_id, opening_reference)
  WHERE opening_reference IS NOT NULL;

CREATE FUNCTION supply_chain_purchasing_order_keeps_opening() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  IF NEW.opening <> OLD.opening
    OR NEW.opening_reference IS DISTINCT FROM OLD.opening_reference THEN
    RAISE EXCEPTION 'a purchase order keeps its opening mark and reference'
      USING ERRCODE = 'restrict_violation';
  END IF;
  RETURN NEW;
END
$$;

CREATE TRIGGER supply_chain_purchasing_orders_opening
  BEFORE UPDATE ON supply_chain_purchasing_orders
  FOR EACH ROW EXECUTE FUNCTION supply_chain_purchasing_order_keeps_opening();
