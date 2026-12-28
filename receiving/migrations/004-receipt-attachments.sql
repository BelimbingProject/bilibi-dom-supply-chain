-- Private Base Media attachments bound to a goods receipt.
-- Media owns the bytes, scanning and download streaming; this table records
-- each submitted attachment public_id and display filename on one receipt
-- within the same company. Append-only (UPDATE/DELETE/TRUNCATE refused).
CREATE TABLE supply_chain_receiving_receipt_attachments (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  receipt_id bigint NOT NULL,
  public_id text NOT NULL CHECK (length(public_id) = 26),
  name text NOT NULL CHECK (length(name) BETWEEN 1 AND 255),
  inserted_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT supply_chain_receiving_receipt_attachments_receipt_fkey
    FOREIGN KEY (receipt_id, company_id)
    REFERENCES supply_chain_receiving_receipts (id, company_id) ON DELETE RESTRICT,
  CONSTRAINT supply_chain_receiving_receipt_attachments_unique
    UNIQUE (tenant_id, receipt_id, public_id)
);

CREATE INDEX supply_chain_receiving_receipt_attachments_receipt_idx
  ON supply_chain_receiving_receipt_attachments (tenant_id, company_id, receipt_id, id);

CREATE INDEX supply_chain_receiving_receipt_attachments_public_idx
  ON supply_chain_receiving_receipt_attachments (tenant_id, public_id);

CREATE TRIGGER supply_chain_receiving_receipt_attachments_immutable
  BEFORE UPDATE OR DELETE ON supply_chain_receiving_receipt_attachments
  FOR EACH ROW EXECUTE FUNCTION supply_chain_receiving_refuse_change();

CREATE TRIGGER supply_chain_receiving_receipt_attachments_no_truncate
  BEFORE TRUNCATE ON supply_chain_receiving_receipt_attachments
  FOR EACH STATEMENT EXECUTE FUNCTION supply_chain_receiving_refuse_change();
