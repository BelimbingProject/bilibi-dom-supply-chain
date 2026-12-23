-- Receiving 003: opening receipts. A company moving from another system
-- records goods that arrived before it started here: the receipt counts on the
-- order, and its stock is already in the opening balance. Every existing
-- receipt keeps `opening = false`.

ALTER TABLE supply_chain_receiving_receipts
  ADD COLUMN opening boolean NOT NULL DEFAULT false,
  ADD COLUMN opening_reference varchar(100),
  -- A reversal of an opening receipt is an opening row without a reference.
  ADD CONSTRAINT supply_chain_receiving_receipts_opening_reference
    CHECK ((opening AND kind = 'receipt') = (opening_reference IS NOT NULL));

-- A rerun with the same reference cannot record the receipt twice.
CREATE UNIQUE INDEX supply_chain_receiving_receipts_opening_reference_unique
  ON supply_chain_receiving_receipts (company_id, opening_reference)
  WHERE opening_reference IS NOT NULL;

CREATE FUNCTION supply_chain_receiving_receipt_keeps_opening() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  IF NEW.opening <> OLD.opening
    OR NEW.opening_reference IS DISTINCT FROM OLD.opening_reference THEN
    RAISE EXCEPTION 'a goods receipt keeps its opening mark and reference'
      USING ERRCODE = 'restrict_violation';
  END IF;
  RETURN NEW;
END
$$;

CREATE TRIGGER supply_chain_receiving_receipts_opening
  BEFORE UPDATE ON supply_chain_receiving_receipts
  FOR EACH ROW EXECUTE FUNCTION supply_chain_receiving_receipt_keeps_opening();
