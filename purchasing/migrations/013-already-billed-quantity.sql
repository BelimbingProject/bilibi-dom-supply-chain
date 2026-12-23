-- Existing orders have no recorded billing history from before entry.
ALTER TABLE supply_chain_purchasing_order_lines
  ADD COLUMN already_billed_quantity numeric(20, 4) NOT NULL DEFAULT 0
    CHECK (already_billed_quantity >= 0 AND already_billed_quantity <> 'NaN');

-- Receipts and reversals change received_quantity only. Keep the imported
-- quantity fixed even while the order is a draft.
CREATE TRIGGER supply_chain_purchasing_order_lines_keep_already_billed
  BEFORE UPDATE OF already_billed_quantity ON supply_chain_purchasing_order_lines
  FOR EACH ROW WHEN (OLD.already_billed_quantity IS DISTINCT FROM NEW.already_billed_quantity)
  EXECUTE FUNCTION supply_chain_purchasing_refuse_change();
