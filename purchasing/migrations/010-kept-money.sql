-- Order lines, tax and totals are now rounded to the currency's decimals.
-- What people already acted on keeps the figures it had: these rows are
-- written once, here, and nothing adds to them later.

-- The subtotal, tax and total each order past draft showed, at the two
-- decimals every page used. They hold while the order keeps the submission
-- they were shown under: changed lines submit it again, under a new time.
CREATE TABLE supply_chain_purchasing_order_kept_totals (
  order_id bigint PRIMARY KEY, tenant_id bigint NOT NULL, company_id bigint NOT NULL,
  submitted_at timestamp(6),
  subtotal numeric(28, 2) NOT NULL, tax_total numeric(28, 2) NOT NULL,
  total numeric(28, 2) NOT NULL,
  CONSTRAINT supply_chain_purchasing_order_kept_totals_order_fkey
    FOREIGN KEY (order_id, company_id)
    REFERENCES supply_chain_purchasing_orders (id, company_id) ON DELETE RESTRICT
);

INSERT INTO supply_chain_purchasing_order_kept_totals
  (order_id, tenant_id, company_id, submitted_at, subtotal, tax_total, total)
SELECT o.id, o.tenant_id, o.company_id, o.submitted_at,
  round(COALESCE(sum(l.quantity * l.unit_price), 0), 2),
  round(COALESCE(sum(l.quantity * l.unit_price * COALESCE(l.tax_rate, 0) * 0.01), 0), 2),
  round(COALESCE(sum(l.quantity * l.unit_price
    + l.quantity * l.unit_price * COALESCE(l.tax_rate, 0) * 0.01), 0), 2)
FROM supply_chain_purchasing_orders o
LEFT JOIN supply_chain_purchasing_order_lines l
  ON l.order_id = o.id AND l.superseded_by_amendment_id IS NULL
WHERE o.status <> 'draft'
GROUP BY o.id;

-- The amount text of each request now waiting for approval. Workflow refuses
-- a decision whose facts differ from the ones it saved at submission, so a
-- round already open is decided on the text it was opened with. It holds for
-- that version of the request; a later submission has a new one.
CREATE TABLE supply_chain_purchasing_request_kept_amounts (
  request_id bigint PRIMARY KEY, tenant_id bigint NOT NULL, company_id bigint NOT NULL,
  version bigint NOT NULL, amount text NOT NULL,
  CONSTRAINT supply_chain_purchasing_request_kept_amounts_request_fkey
    FOREIGN KEY (request_id, company_id)
    REFERENCES supply_chain_purchasing_requests (id, company_id) ON DELETE RESTRICT
);

INSERT INTO supply_chain_purchasing_request_kept_amounts
  (request_id, tenant_id, company_id, version, amount)
SELECT r.id, r.tenant_id, r.company_id, r.version,
  CASE WHEN COALESCE(sum(l.quantity * l.estimated_unit_price), 0) = 0 THEN '0'
    ELSE sum(l.quantity * l.estimated_unit_price)::text END
FROM supply_chain_purchasing_requests r
LEFT JOIN supply_chain_purchasing_request_lines l ON l.request_id = r.id
WHERE r.status = 'submitted' AND r.approval_request_id IS NOT NULL
GROUP BY r.id;

CREATE TRIGGER supply_chain_purchasing_order_kept_totals_fixed
  BEFORE INSERT OR UPDATE OR DELETE ON supply_chain_purchasing_order_kept_totals
  FOR EACH ROW EXECUTE FUNCTION supply_chain_purchasing_refuse_change();
CREATE TRIGGER supply_chain_purchasing_order_kept_totals_no_truncate
  BEFORE TRUNCATE ON supply_chain_purchasing_order_kept_totals
  FOR EACH STATEMENT EXECUTE FUNCTION supply_chain_purchasing_refuse_change();
CREATE TRIGGER supply_chain_purchasing_request_kept_amounts_fixed
  BEFORE INSERT OR UPDATE OR DELETE ON supply_chain_purchasing_request_kept_amounts
  FOR EACH ROW EXECUTE FUNCTION supply_chain_purchasing_refuse_change();
CREATE TRIGGER supply_chain_purchasing_request_kept_amounts_no_truncate
  BEFORE TRUNCATE ON supply_chain_purchasing_request_kept_amounts
  FOR EACH STATEMENT EXECUTE FUNCTION supply_chain_purchasing_refuse_change();
