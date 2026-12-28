-- Private Base Media attachments bound to a purchase request.
-- Media owns the bytes, scanning and download streaming; this table records
-- each submitted attachment public_id and display filename on one request
-- within the same company. Append-only (UPDATE/DELETE/TRUNCATE refused).
CREATE TABLE supply_chain_purchasing_request_attachments (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  request_id bigint NOT NULL,
  public_id text NOT NULL CHECK (length(public_id) = 26),
  name text NOT NULL CHECK (length(name) BETWEEN 1 AND 255),
  inserted_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT supply_chain_purchasing_request_attachments_request_fkey
    FOREIGN KEY (request_id, company_id)
    REFERENCES supply_chain_purchasing_requests (id, company_id) ON DELETE RESTRICT,
  CONSTRAINT supply_chain_purchasing_request_attachments_unique
    UNIQUE (tenant_id, request_id, public_id)
);

CREATE INDEX supply_chain_purchasing_request_attachments_request_idx
  ON supply_chain_purchasing_request_attachments (tenant_id, company_id, request_id, id);

CREATE INDEX supply_chain_purchasing_request_attachments_public_idx
  ON supply_chain_purchasing_request_attachments (tenant_id, public_id);

CREATE TRIGGER supply_chain_purchasing_request_attachments_immutable
  BEFORE UPDATE OR DELETE ON supply_chain_purchasing_request_attachments
  FOR EACH ROW EXECUTE FUNCTION supply_chain_purchasing_refuse_change();

CREATE TRIGGER supply_chain_purchasing_request_attachments_no_truncate
  BEFORE TRUNCATE ON supply_chain_purchasing_request_attachments
  FOR EACH STATEMENT EXECUTE FUNCTION supply_chain_purchasing_refuse_change();
