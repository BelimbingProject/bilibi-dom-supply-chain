-- A goods receipt may answer one delivery notice of its order. The notice
-- belongs to Purchasing, so its id and number are kept here as data, not as
-- a foreign key; Purchasing checks the notice when the receipt is saved and
-- again when it is posted. Existing receipts answer no notice and stay NULL.
ALTER TABLE supply_chain_receiving_receipts
  ADD COLUMN delivery_notice_id bigint,
  ADD COLUMN delivery_notice_number bigint,
  ADD CONSTRAINT supply_chain_receiving_receipts_delivery_notice CHECK (
    (delivery_notice_id IS NULL) = (delivery_notice_number IS NULL)
    AND (delivery_notice_id IS NULL OR (delivery_notice_id > 0 AND NOT opening))
  );

CREATE INDEX supply_chain_receiving_receipts_delivery_notice_idx
  ON supply_chain_receiving_receipts (tenant_id, company_id, delivery_notice_id)
  WHERE delivery_notice_id IS NOT NULL;

-- A receipt keeps the notice it was saved against.
CREATE FUNCTION supply_chain_receiving_receipt_keeps_notice() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  IF NEW.delivery_notice_id IS DISTINCT FROM OLD.delivery_notice_id
    OR NEW.delivery_notice_number IS DISTINCT FROM OLD.delivery_notice_number THEN
    RAISE EXCEPTION 'a goods receipt keeps its delivery notice'
      USING ERRCODE = 'restrict_violation';
  END IF;
  RETURN NEW;
END
$$;

CREATE TRIGGER supply_chain_receiving_receipts_keep_notice
  BEFORE UPDATE ON supply_chain_receiving_receipts
  FOR EACH ROW EXECUTE FUNCTION supply_chain_receiving_receipt_keeps_notice();
