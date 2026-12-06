-- Purchasing 006: purchase-request routing facts (currency, category,
-- estimated unit price, version and Workflow approval-request link) for
-- multi-stage approval on base/workflow, plus order-line unit weight and
-- expected order charges for landed cost allocation.

ALTER TABLE supply_chain_purchasing_requests
  ADD COLUMN currency_code varchar(3),
  ADD COLUMN category varchar(100),
  ADD COLUMN version bigint NOT NULL DEFAULT 1,
  ADD COLUMN approval_request_id bigint,
  ADD CONSTRAINT supply_chain_purchasing_requests_currency_code
    CHECK (currency_code IS NULL OR currency_code ~ '^[A-Z]{3}$'),
  ADD CONSTRAINT supply_chain_purchasing_requests_version
    CHECK (version > 0);

CREATE INDEX supply_chain_purchasing_requests_approval_request_index
  ON supply_chain_purchasing_requests (tenant_id, approval_request_id)
  WHERE approval_request_id IS NOT NULL;

ALTER TABLE supply_chain_purchasing_request_lines
  ADD COLUMN estimated_unit_price numeric(20, 4),
  ADD CONSTRAINT supply_chain_purchasing_request_lines_estimated_unit_price
    CHECK (estimated_unit_price IS NULL OR estimated_unit_price >= 0);

CREATE OR REPLACE FUNCTION supply_chain_purchasing_request_header_rules() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  IF NEW.tenant_id <> OLD.tenant_id OR NEW.company_id <> OLD.company_id
    OR NEW.request_number <> OLD.request_number
    OR NEW.created_by_user_id <> OLD.created_by_user_id
    OR NEW.created_by_impersonator_id IS DISTINCT FROM OLD.created_by_impersonator_id THEN
    RAISE EXCEPTION 'a purchase request keeps its company, number and creator'
      USING ERRCODE = 'restrict_violation';
  END IF;

  IF NEW.status <> OLD.status THEN
    IF (OLD.status, NEW.status) NOT IN (('draft', 'submitted'), ('draft', 'cancelled'),
      ('submitted', 'draft'), ('submitted', 'approved'), ('submitted', 'rejected'),
      ('submitted', 'cancelled'), ('approved', 'cancelled')) THEN
      RAISE EXCEPTION 'a purchase request does not go from % to %', OLD.status, NEW.status
        USING ERRCODE = 'restrict_violation';
    END IF;
  ELSIF OLD.status = 'submitted'
    AND OLD.approval_request_id IS NULL
    AND NEW.approval_request_id IS NOT NULL THEN
    -- Linking a submitted request to its Workflow approval round in the same
    -- submission transaction does not alter its business fields.
    NULL;
  ELSIF OLD.status <> 'draft' THEN
    RAISE EXCEPTION 'purchase request % is %: it changes only by a status transition',
      OLD.id, OLD.status
      USING ERRCODE = 'restrict_violation';
  END IF;

  IF OLD.status <> 'draft' AND (NEW.title <> OLD.title
    OR NEW.justification IS DISTINCT FROM OLD.justification
    OR NEW.needed_on IS DISTINCT FROM OLD.needed_on
    OR NEW.currency_code IS DISTINCT FROM OLD.currency_code
    OR NEW.category IS DISTINCT FROM OLD.category) THEN
    RAISE EXCEPTION 'purchase request % is %: its title, justification, date, currency and category are fixed',
      OLD.id, OLD.status
      USING ERRCODE = 'restrict_violation';
  END IF;

  RETURN NEW;
END
$$;

ALTER TABLE supply_chain_purchasing_suppliers
  ADD CONSTRAINT supply_chain_purchasing_suppliers_tenant_company_id_unique
    UNIQUE (tenant_id, company_id, id);

ALTER TABLE supply_chain_purchasing_order_lines
  ADD COLUMN unit_weight numeric(20, 4),
  ADD CONSTRAINT supply_chain_purchasing_order_lines_unit_weight
    CHECK (unit_weight IS NULL OR unit_weight >= 0);

CREATE TABLE supply_chain_purchasing_order_charges (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  order_id bigint NOT NULL,
  line_number integer NOT NULL,
  description varchar(500) NOT NULL,
  charge_type varchar(100),
  supplier_id bigint,
  currency_code varchar(3) NOT NULL,
  amount numeric(20, 4) NOT NULL,
  allocation_method varchar(20) NOT NULL,
  CONSTRAINT supply_chain_purchasing_order_charges_order_fkey
    FOREIGN KEY (order_id, company_id)
    REFERENCES supply_chain_purchasing_orders (id, company_id) ON DELETE RESTRICT,
  CONSTRAINT supply_chain_purchasing_order_charges_supplier_fkey
    FOREIGN KEY (supplier_id, company_id)
    REFERENCES supply_chain_purchasing_suppliers (id, company_id) ON DELETE RESTRICT,
  CONSTRAINT supply_chain_purchasing_order_charges_order_line_unique
    UNIQUE (order_id, line_number),
  CONSTRAINT supply_chain_purchasing_order_charges_line_number CHECK (line_number > 0),
  CONSTRAINT supply_chain_purchasing_order_charges_currency_code
    CHECK (currency_code ~ '^[A-Z]{3}$'),
  CONSTRAINT supply_chain_purchasing_order_charges_amount CHECK (amount > 0),
  CONSTRAINT supply_chain_purchasing_order_charges_allocation_method
    CHECK (allocation_method IN ('value', 'quantity', 'weight'))
);

CREATE INDEX supply_chain_purchasing_order_charges_order_id_index
  ON supply_chain_purchasing_order_charges (order_id, line_number);

CREATE FUNCTION supply_chain_purchasing_order_charge_rules() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
  order_status varchar(20);
  subject_id bigint;
BEGIN
  IF TG_OP = 'DELETE' THEN
    subject_id := OLD.order_id;
  ELSE
    subject_id := NEW.order_id;
  END IF;

  IF TG_OP = 'UPDATE' AND (NEW.tenant_id <> OLD.tenant_id OR NEW.company_id <> OLD.company_id
    OR NEW.order_id <> OLD.order_id) THEN
    RAISE EXCEPTION 'a purchase order charge keeps its order'
      USING ERRCODE = 'restrict_violation';
  END IF;

  SELECT status INTO order_status FROM supply_chain_purchasing_orders WHERE id = subject_id;

  IF order_status IS DISTINCT FROM 'draft' THEN
    RAISE EXCEPTION 'purchase order % is %: its charges are fixed', subject_id, order_status
      USING ERRCODE = 'restrict_violation';
  END IF;

  IF TG_OP = 'DELETE' THEN
    RETURN OLD;
  END IF;

  RETURN NEW;
END
$$;

CREATE TRIGGER supply_chain_purchasing_order_charges_rules
  BEFORE INSERT OR UPDATE OR DELETE ON supply_chain_purchasing_order_charges
  FOR EACH ROW EXECUTE FUNCTION supply_chain_purchasing_order_charge_rules();

CREATE TRIGGER supply_chain_purchasing_order_charges_no_truncate
  BEFORE TRUNCATE ON supply_chain_purchasing_order_charges
  FOR EACH STATEMENT EXECUTE FUNCTION supply_chain_purchasing_refuse_change();
