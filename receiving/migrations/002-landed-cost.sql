-- Receiving 002: receipt currency/price/weight snapshots and landed cost
-- allocations (freight, handling and similar charges allocated across posted
-- goods receipt lines by value, quantity or weight).

ALTER TABLE supply_chain_receiving_receipts
  ADD COLUMN currency_code varchar(3),
  ADD CONSTRAINT supply_chain_receiving_receipts_currency_code
    CHECK (currency_code IS NULL OR currency_code ~ '^[A-Z]{3}$');

ALTER TABLE supply_chain_receiving_receipt_lines
  ADD COLUMN unit_price numeric(20, 4) NOT NULL DEFAULT 0,
  ADD COLUMN unit_weight numeric(20, 4),
  ADD CONSTRAINT supply_chain_receiving_receipt_lines_unit_price CHECK (unit_price >= 0),
  ADD CONSTRAINT supply_chain_receiving_receipt_lines_unit_weight
    CHECK (unit_weight IS NULL OR unit_weight >= 0);

CREATE TABLE supply_chain_receiving_landed_costs (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  landed_cost_number bigint NOT NULL,
  kind varchar(20) NOT NULL DEFAULT 'allocation',
  status varchar(20) NOT NULL DEFAULT 'draft',
  reverses_landed_cost_id bigint,
  reason varchar(500),
  effective_on date NOT NULL,
  currency_code varchar(3) NOT NULL,
  supplier_id bigint,
  reference varchar(100),
  notes varchar(1000),
  created_by_user_id bigint NOT NULL,
  created_by_impersonator_id bigint,
  posted_by_user_id bigint,
  posted_by_impersonator_id bigint,
  posted_at timestamp(6),
  cancelled_at timestamp(6),
  inserted_at timestamp(0) NOT NULL,
  updated_at timestamp(0) NOT NULL,
  CONSTRAINT supply_chain_receiving_landed_costs_id_company_unique UNIQUE (id, company_id),
  CONSTRAINT supply_chain_receiving_landed_costs_company_number_unique
    UNIQUE (company_id, landed_cost_number),
  CONSTRAINT supply_chain_receiving_landed_costs_reverses_fkey
    FOREIGN KEY (reverses_landed_cost_id, company_id)
    REFERENCES supply_chain_receiving_landed_costs (id, company_id) ON DELETE RESTRICT,
  CONSTRAINT supply_chain_receiving_landed_costs_supplier_fkey
    FOREIGN KEY (tenant_id, company_id, supplier_id)
    REFERENCES supply_chain_purchasing_suppliers (tenant_id, company_id, id) ON DELETE RESTRICT,
  CONSTRAINT supply_chain_receiving_landed_costs_number CHECK (landed_cost_number > 0),
  CONSTRAINT supply_chain_receiving_landed_costs_kind CHECK (kind IN ('allocation', 'reversal')),
  CONSTRAINT supply_chain_receiving_landed_costs_status
    CHECK (status IN ('draft', 'posted', 'cancelled')),
  CONSTRAINT supply_chain_receiving_landed_costs_currency_code
    CHECK (currency_code ~ '^[A-Z]{3}$'),
  CONSTRAINT supply_chain_receiving_landed_costs_reversal CHECK (
    (kind = 'allocation' AND reverses_landed_cost_id IS NULL AND reason IS NULL)
    OR (kind = 'reversal' AND reverses_landed_cost_id IS NOT NULL AND reason IS NOT NULL)
  ),
  CONSTRAINT supply_chain_receiving_landed_costs_not_self_reversal
    CHECK (reverses_landed_cost_id IS NULL OR reverses_landed_cost_id <> id),
  CONSTRAINT supply_chain_receiving_landed_costs_lifecycle CHECK (
    (status = 'draft' AND posted_by_user_id IS NULL AND posted_by_impersonator_id IS NULL
      AND posted_at IS NULL AND cancelled_at IS NULL)
    OR (status = 'posted' AND posted_by_user_id IS NOT NULL AND posted_at IS NOT NULL
      AND cancelled_at IS NULL)
    OR (status = 'cancelled' AND posted_by_user_id IS NULL AND posted_by_impersonator_id IS NULL
      AND posted_at IS NULL AND cancelled_at IS NOT NULL)
  )
);

CREATE UNIQUE INDEX supply_chain_receiving_landed_costs_reversal_unique
  ON supply_chain_receiving_landed_costs (reverses_landed_cost_id) WHERE status <> 'cancelled';
CREATE INDEX supply_chain_receiving_landed_costs_tenant_company_status_index
  ON supply_chain_receiving_landed_costs (tenant_id, company_id, status);

CREATE TABLE supply_chain_receiving_landed_cost_receipts (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  landed_cost_id bigint NOT NULL,
  receipt_id bigint NOT NULL,
  CONSTRAINT supply_chain_receiving_landed_cost_receipts_lc_fkey
    FOREIGN KEY (landed_cost_id, company_id)
    REFERENCES supply_chain_receiving_landed_costs (id, company_id) ON DELETE RESTRICT,
  CONSTRAINT supply_chain_receiving_landed_cost_receipts_receipt_fkey
    FOREIGN KEY (receipt_id, company_id)
    REFERENCES supply_chain_receiving_receipts (id, company_id) ON DELETE RESTRICT,
  CONSTRAINT supply_chain_receiving_landed_cost_receipts_unique
    UNIQUE (landed_cost_id, receipt_id)
);

CREATE INDEX supply_chain_receiving_landed_cost_receipts_receipt_index
  ON supply_chain_receiving_landed_cost_receipts (company_id, receipt_id);

CREATE TABLE supply_chain_receiving_landed_cost_charges (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  landed_cost_id bigint NOT NULL,
  line_number integer NOT NULL,
  description varchar(500) NOT NULL,
  charge_type varchar(100),
  supplier_id bigint,
  reference varchar(100),
  currency_code varchar(3) NOT NULL,
  amount numeric(20, 4) NOT NULL,
  allocation_method varchar(20) NOT NULL,
  exchange_rate numeric(30, 12),
  rate_date date,
  rate_path varchar(20),
  allocated_amount numeric(20, 4),
  CONSTRAINT supply_chain_receiving_landed_cost_charges_id_company_unique
    UNIQUE (id, company_id),
  CONSTRAINT supply_chain_receiving_landed_cost_charges_lc_fkey
    FOREIGN KEY (landed_cost_id, company_id)
    REFERENCES supply_chain_receiving_landed_costs (id, company_id) ON DELETE RESTRICT,
  CONSTRAINT supply_chain_receiving_landed_cost_charges_supplier_fkey
    FOREIGN KEY (tenant_id, company_id, supplier_id)
    REFERENCES supply_chain_purchasing_suppliers (tenant_id, company_id, id) ON DELETE RESTRICT,
  CONSTRAINT supply_chain_receiving_landed_cost_charges_lc_line_unique
    UNIQUE (landed_cost_id, line_number),
  CONSTRAINT supply_chain_receiving_landed_cost_charges_line_number CHECK (line_number > 0),
  CONSTRAINT supply_chain_receiving_landed_cost_charges_currency_code
    CHECK (currency_code ~ '^[A-Z]{3}$'),
  CONSTRAINT supply_chain_receiving_landed_cost_charges_amount CHECK (amount > 0),
  CONSTRAINT supply_chain_receiving_landed_cost_charges_method
    CHECK (allocation_method IN ('value', 'quantity', 'weight'))
);

CREATE TABLE supply_chain_receiving_landed_cost_allocations (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  landed_cost_id bigint NOT NULL,
  charge_id bigint NOT NULL,
  receipt_id bigint NOT NULL,
  receipt_line_id bigint NOT NULL,
  order_id bigint NOT NULL,
  order_line_id bigint NOT NULL,
  basis_value numeric(24, 6) NOT NULL,
  allocated_amount numeric(20, 4) NOT NULL,
  unit_cost_delta numeric(20, 4) NOT NULL,
  CONSTRAINT supply_chain_receiving_landed_cost_allocations_lc_fkey
    FOREIGN KEY (landed_cost_id, company_id)
    REFERENCES supply_chain_receiving_landed_costs (id, company_id) ON DELETE RESTRICT,
  CONSTRAINT supply_chain_receiving_landed_cost_allocations_charge_fkey
    FOREIGN KEY (charge_id, company_id)
    REFERENCES supply_chain_receiving_landed_cost_charges (id, company_id) ON DELETE RESTRICT,
  CONSTRAINT supply_chain_receiving_landed_cost_allocations_receipt_fkey
    FOREIGN KEY (receipt_id, company_id)
    REFERENCES supply_chain_receiving_receipts (id, company_id) ON DELETE RESTRICT,
  CONSTRAINT supply_chain_receiving_landed_cost_allocations_unique
    UNIQUE (landed_cost_id, charge_id, receipt_line_id),
  CONSTRAINT supply_chain_receiving_landed_cost_allocations_basis CHECK (basis_value > 0),
  CONSTRAINT supply_chain_receiving_landed_cost_allocations_amount CHECK (allocated_amount >= 0),
  CONSTRAINT supply_chain_receiving_landed_cost_allocations_delta CHECK (unit_cost_delta >= 0)
);

CREATE INDEX supply_chain_receiving_landed_cost_allocations_receipt_line_index
  ON supply_chain_receiving_landed_cost_allocations (company_id, receipt_line_id);

CREATE TABLE supply_chain_receiving_landed_cost_events (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  landed_cost_id bigint NOT NULL,
  from_status varchar(20),
  to_status varchar(20) NOT NULL,
  actor_user_id bigint NOT NULL,
  actor_impersonator_id bigint,
  reason varchar(500),
  occurred_at timestamp(6) NOT NULL,
  CONSTRAINT supply_chain_receiving_landed_cost_events_lc_fkey
    FOREIGN KEY (landed_cost_id, company_id)
    REFERENCES supply_chain_receiving_landed_costs (id, company_id) ON DELETE RESTRICT
);

CREATE INDEX supply_chain_receiving_landed_cost_events_lc_id_index
  ON supply_chain_receiving_landed_cost_events (landed_cost_id, id);

CREATE FUNCTION supply_chain_receiving_number_landed_cost() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  IF NEW.status <> 'draft' THEN
    RAISE EXCEPTION 'a new landed cost is a draft' USING ERRCODE = 'restrict_violation';
  END IF;
  NEW.landed_cost_number := COALESCE(
    (SELECT max(landed_cost_number) FROM supply_chain_receiving_landed_costs
     WHERE company_id = NEW.company_id), 0) + 1;
  RETURN NEW;
END
$$;

CREATE FUNCTION supply_chain_receiving_landed_cost_header_rules() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  IF NEW.tenant_id <> OLD.tenant_id OR NEW.company_id <> OLD.company_id
    OR NEW.landed_cost_number <> OLD.landed_cost_number OR NEW.kind <> OLD.kind
    OR NEW.reverses_landed_cost_id IS DISTINCT FROM OLD.reverses_landed_cost_id
    OR NEW.reason IS DISTINCT FROM OLD.reason
    OR NEW.created_by_user_id <> OLD.created_by_user_id
    OR NEW.created_by_impersonator_id IS DISTINCT FROM OLD.created_by_impersonator_id THEN
    RAISE EXCEPTION 'a landed cost keeps its company, number, kind and creator'
      USING ERRCODE = 'restrict_violation';
  END IF;
  IF NEW.status <> OLD.status THEN
    IF (OLD.status, NEW.status) NOT IN (('draft', 'posted'), ('draft', 'cancelled')) THEN
      RAISE EXCEPTION 'a landed cost does not go from % to %', OLD.status, NEW.status
        USING ERRCODE = 'restrict_violation';
    END IF;
    IF NEW.effective_on <> OLD.effective_on
      OR NEW.currency_code <> OLD.currency_code
      OR NEW.supplier_id IS DISTINCT FROM OLD.supplier_id
      OR NEW.reference IS DISTINCT FROM OLD.reference
      OR NEW.notes IS DISTINCT FROM OLD.notes THEN
      RAISE EXCEPTION 'a landed cost is not edited in the same change as a transition'
        USING ERRCODE = 'restrict_violation';
    END IF;
  ELSIF OLD.status <> 'draft' THEN
    RAISE EXCEPTION 'landed cost % is %: it is fixed', OLD.id, OLD.status
      USING ERRCODE = 'restrict_violation';
  END IF;
  RETURN NEW;
END
$$;

CREATE FUNCTION supply_chain_receiving_landed_cost_child_rules() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
  lc_status varchar(20);
  subject_id bigint;
BEGIN
  IF TG_OP = 'DELETE' THEN
    subject_id := OLD.landed_cost_id;
  ELSE
    subject_id := NEW.landed_cost_id;
  END IF;
  IF TG_OP = 'UPDATE' AND (NEW.tenant_id <> OLD.tenant_id OR NEW.company_id <> OLD.company_id
    OR NEW.landed_cost_id <> OLD.landed_cost_id) THEN
    RAISE EXCEPTION 'a landed cost row keeps its landed cost' USING ERRCODE = 'restrict_violation';
  END IF;
  SELECT status INTO lc_status FROM supply_chain_receiving_landed_costs WHERE id = subject_id;
  IF lc_status IS DISTINCT FROM 'draft' THEN
    RAISE EXCEPTION 'landed cost % is %: its rows are fixed', subject_id, lc_status
      USING ERRCODE = 'restrict_violation';
  END IF;
  IF TG_OP = 'DELETE' THEN
    RETURN OLD;
  END IF;
  RETURN NEW;
END
$$;

CREATE FUNCTION supply_chain_receiving_landed_cost_audited() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
  previous varchar(20);
BEGIN
  IF TG_OP = 'UPDATE' THEN
    IF NEW.status = OLD.status THEN
      RETURN NULL;
    END IF;
    previous := OLD.status;
  END IF;
  IF NOT EXISTS (
    SELECT 1 FROM supply_chain_receiving_landed_cost_events
    WHERE landed_cost_id = NEW.id AND company_id = NEW.company_id
      AND from_status IS NOT DISTINCT FROM previous AND to_status = NEW.status
  ) THEN
    RAISE EXCEPTION 'landed cost % has no history row for transition to %', NEW.id, NEW.status
      USING ERRCODE = 'restrict_violation';
  END IF;
  RETURN NULL;
END
$$;

CREATE TRIGGER supply_chain_receiving_landed_costs_number
  BEFORE INSERT ON supply_chain_receiving_landed_costs
  FOR EACH ROW EXECUTE FUNCTION supply_chain_receiving_number_landed_cost();

CREATE TRIGGER supply_chain_receiving_landed_costs_header_rules
  BEFORE UPDATE ON supply_chain_receiving_landed_costs
  FOR EACH ROW EXECUTE FUNCTION supply_chain_receiving_landed_cost_header_rules();

CREATE TRIGGER supply_chain_receiving_landed_costs_keep
  BEFORE DELETE ON supply_chain_receiving_landed_costs
  FOR EACH ROW EXECUTE FUNCTION supply_chain_receiving_refuse_change();

CREATE TRIGGER supply_chain_receiving_landed_costs_no_truncate
  BEFORE TRUNCATE ON supply_chain_receiving_landed_costs
  FOR EACH STATEMENT EXECUTE FUNCTION supply_chain_receiving_refuse_change();

CREATE CONSTRAINT TRIGGER supply_chain_receiving_landed_costs_audited
  AFTER INSERT OR UPDATE ON supply_chain_receiving_landed_costs
  DEFERRABLE INITIALLY DEFERRED
  FOR EACH ROW EXECUTE FUNCTION supply_chain_receiving_landed_cost_audited();

CREATE TRIGGER supply_chain_receiving_landed_cost_receipts_rules
  BEFORE INSERT OR UPDATE OR DELETE ON supply_chain_receiving_landed_cost_receipts
  FOR EACH ROW EXECUTE FUNCTION supply_chain_receiving_landed_cost_child_rules();

CREATE TRIGGER supply_chain_receiving_landed_cost_receipts_no_truncate
  BEFORE TRUNCATE ON supply_chain_receiving_landed_cost_receipts
  FOR EACH STATEMENT EXECUTE FUNCTION supply_chain_receiving_refuse_change();

CREATE TRIGGER supply_chain_receiving_landed_cost_charges_rules
  BEFORE INSERT OR UPDATE OR DELETE ON supply_chain_receiving_landed_cost_charges
  FOR EACH ROW EXECUTE FUNCTION supply_chain_receiving_landed_cost_child_rules();

CREATE TRIGGER supply_chain_receiving_landed_cost_charges_no_truncate
  BEFORE TRUNCATE ON supply_chain_receiving_landed_cost_charges
  FOR EACH STATEMENT EXECUTE FUNCTION supply_chain_receiving_refuse_change();

CREATE TRIGGER supply_chain_receiving_landed_cost_allocations_rules
  BEFORE INSERT OR UPDATE OR DELETE ON supply_chain_receiving_landed_cost_allocations
  FOR EACH ROW EXECUTE FUNCTION supply_chain_receiving_landed_cost_child_rules();

CREATE TRIGGER supply_chain_receiving_landed_cost_allocations_no_truncate
  BEFORE TRUNCATE ON supply_chain_receiving_landed_cost_allocations
  FOR EACH STATEMENT EXECUTE FUNCTION supply_chain_receiving_refuse_change();

CREATE TRIGGER supply_chain_receiving_landed_cost_events_stamp
  BEFORE INSERT ON supply_chain_receiving_landed_cost_events
  FOR EACH ROW EXECUTE FUNCTION supply_chain_receiving_stamp();

CREATE TRIGGER supply_chain_receiving_landed_cost_events_keep
  BEFORE UPDATE OR DELETE ON supply_chain_receiving_landed_cost_events
  FOR EACH ROW EXECUTE FUNCTION supply_chain_receiving_refuse_change();

CREATE TRIGGER supply_chain_receiving_landed_cost_events_no_truncate
  BEFORE TRUNCATE ON supply_chain_receiving_landed_cost_events
  FOR EACH STATEMENT EXECUTE FUNCTION supply_chain_receiving_refuse_change();
