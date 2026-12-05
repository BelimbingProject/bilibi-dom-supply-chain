-- Purchasing 004: supplier price agreements, purchase returns (a debit for
-- goods sent back against received order lines), and tenant custom values on
-- purchase requests and purchase orders.
--
-- A price agreement is one effective-dated unit price for a supplier, item
-- reference, currency and minimum quantity. Overlapping dates for that same
-- break are refused by the facade under the company lock. Nothing is deleted.
--
-- A purchase return is numbered per company without gaps. It is a draft until
-- submitted, then posted by someone else, which reduces the order line's
-- received quantity. A closed order is reopened to partially received first,
-- which the order line rules require before a received quantity changes.
--
-- custom_fields holds the tenant's values for record types purchase_request
-- and purchase_order. Definitions stay in base/custom_fields.

CREATE TABLE supply_chain_purchasing_price_agreements (
  id bigserial PRIMARY KEY, tenant_id bigint NOT NULL, company_id bigint NOT NULL,
  supplier_id bigint NOT NULL, external_item_ref varchar(100) NOT NULL,
  currency_code varchar(3) NOT NULL, min_quantity numeric(20, 4) NOT NULL,
  unit_price numeric(20, 4) NOT NULL, effective_on date NOT NULL, effective_until date,
  active boolean NOT NULL DEFAULT true,
  inserted_at timestamptz(0) NOT NULL, updated_at timestamptz(0) NOT NULL,
  CONSTRAINT supply_chain_purchasing_price_agreements_id_company_unique UNIQUE (id, company_id),
  CONSTRAINT supply_chain_purchasing_price_agreements_supplier_fkey
    FOREIGN KEY (supplier_id, company_id)
    REFERENCES supply_chain_purchasing_suppliers (id, company_id) ON DELETE RESTRICT,
  CONSTRAINT supply_chain_purchasing_price_agreements_currency_code
    CHECK (currency_code ~ '^[A-Z]{3}$'),
  CONSTRAINT supply_chain_purchasing_price_agreements_min_quantity CHECK (min_quantity >= 0),
  CONSTRAINT supply_chain_purchasing_price_agreements_unit_price CHECK (unit_price >= 0),
  CONSTRAINT supply_chain_purchasing_price_agreements_dates
    CHECK (effective_until IS NULL OR effective_until >= effective_on)
);

CREATE INDEX supply_chain_purchasing_price_agreements_lookup
  ON supply_chain_purchasing_price_agreements
  (tenant_id, company_id, supplier_id, currency_code, external_item_ref);

CREATE TRIGGER supply_chain_purchasing_price_agreements_no_truncate
  BEFORE TRUNCATE ON supply_chain_purchasing_price_agreements
  FOR EACH STATEMENT EXECUTE FUNCTION supply_chain_purchasing_refuse_change();
CREATE TRIGGER supply_chain_purchasing_price_agreements_kept
  BEFORE DELETE ON supply_chain_purchasing_price_agreements
  FOR EACH ROW EXECUTE FUNCTION supply_chain_purchasing_refuse_change();

CREATE FUNCTION supply_chain_purchasing_price_agreement_identity() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  IF NEW.tenant_id <> OLD.tenant_id OR NEW.company_id <> OLD.company_id
    OR NEW.supplier_id <> OLD.supplier_id OR NEW.external_item_ref <> OLD.external_item_ref
    OR NEW.currency_code <> OLD.currency_code THEN
    RAISE EXCEPTION 'a price agreement keeps its supplier, item and currency'
      USING ERRCODE = 'restrict_violation';
  END IF;
  RETURN NEW;
END $$;
CREATE TRIGGER supply_chain_purchasing_price_agreements_identity
  BEFORE UPDATE ON supply_chain_purchasing_price_agreements
  FOR EACH ROW EXECUTE FUNCTION supply_chain_purchasing_price_agreement_identity();

CREATE TABLE supply_chain_purchasing_returns (
  id bigserial PRIMARY KEY, tenant_id bigint NOT NULL, company_id bigint NOT NULL,
  return_number bigint NOT NULL, order_id bigint NOT NULL,
  status varchar(20) NOT NULL DEFAULT 'draft', reason varchar(500),
  created_by_user_id bigint NOT NULL, created_by_impersonator_id bigint,
  submitted_by_user_id bigint, submitted_at timestamptz(6),
  posted_by_user_id bigint, posted_at timestamptz(6), cancelled_at timestamptz(6),
  inserted_at timestamptz(0) NOT NULL, updated_at timestamptz(0) NOT NULL,
  CONSTRAINT supply_chain_purchasing_returns_id_company_unique UNIQUE (id, company_id),
  CONSTRAINT supply_chain_purchasing_returns_company_number_unique
    UNIQUE (company_id, return_number),
  CONSTRAINT supply_chain_purchasing_returns_order_fkey
    FOREIGN KEY (order_id, company_id)
    REFERENCES supply_chain_purchasing_orders (id, company_id) ON DELETE RESTRICT,
  CONSTRAINT supply_chain_purchasing_returns_return_number CHECK (return_number > 0),
  CONSTRAINT supply_chain_purchasing_returns_status
    CHECK (status IN ('draft', 'submitted', 'posted', 'cancelled')),
  CONSTRAINT supply_chain_purchasing_returns_lifecycle CHECK (
    (status = 'draft' AND submitted_by_user_id IS NULL AND submitted_at IS NULL
      AND posted_by_user_id IS NULL AND posted_at IS NULL AND cancelled_at IS NULL)
    OR (status = 'submitted' AND submitted_by_user_id IS NOT NULL AND submitted_at IS NOT NULL
      AND posted_by_user_id IS NULL AND posted_at IS NULL AND cancelled_at IS NULL)
    OR (status = 'posted' AND submitted_by_user_id IS NOT NULL AND submitted_at IS NOT NULL
      AND posted_by_user_id IS NOT NULL AND posted_at IS NOT NULL AND cancelled_at IS NULL)
    OR (status = 'cancelled' AND cancelled_at IS NOT NULL AND posted_at IS NULL)
  )
);

CREATE INDEX supply_chain_purchasing_returns_order
  ON supply_chain_purchasing_returns (tenant_id, company_id, order_id, status);

ALTER TABLE supply_chain_purchasing_order_lines
  ADD CONSTRAINT supply_chain_purchasing_order_lines_id_company_unique UNIQUE (id, company_id);

CREATE TABLE supply_chain_purchasing_return_lines (
  id bigserial PRIMARY KEY, tenant_id bigint NOT NULL, company_id bigint NOT NULL,
  return_id bigint NOT NULL, order_line_id bigint NOT NULL,
  description varchar(500) NOT NULL, quantity numeric(20, 4) NOT NULL,
  unit_price numeric(20, 4) NOT NULL,
  CONSTRAINT supply_chain_purchasing_return_lines_return_fkey
    FOREIGN KEY (return_id, company_id)
    REFERENCES supply_chain_purchasing_returns (id, company_id) ON DELETE RESTRICT,
  CONSTRAINT supply_chain_purchasing_return_lines_line_fkey
    FOREIGN KEY (order_line_id, company_id)
    REFERENCES supply_chain_purchasing_order_lines (id, company_id) ON DELETE RESTRICT,
  CONSTRAINT supply_chain_purchasing_return_lines_once UNIQUE (return_id, order_line_id),
  CONSTRAINT supply_chain_purchasing_return_lines_quantity CHECK (quantity > 0),
  CONSTRAINT supply_chain_purchasing_return_lines_unit_price CHECK (unit_price >= 0)
);

CREATE TABLE supply_chain_purchasing_return_events (
  id bigserial PRIMARY KEY, tenant_id bigint NOT NULL, company_id bigint NOT NULL,
  return_id bigint NOT NULL, from_status varchar(20), to_status varchar(20) NOT NULL,
  actor_user_id bigint NOT NULL, actor_impersonator_id bigint, reason varchar(500),
  occurred_at timestamptz(6) NOT NULL,
  CONSTRAINT supply_chain_purchasing_return_events_return_fkey
    FOREIGN KEY (return_id, company_id)
    REFERENCES supply_chain_purchasing_returns (id, company_id) ON DELETE RESTRICT
);

CREATE FUNCTION supply_chain_purchasing_number_return() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  NEW.return_number := COALESCE(
    (SELECT max(return_number) FROM supply_chain_purchasing_returns
     WHERE company_id = NEW.company_id), 0) + 1;
  RETURN NEW;
END $$;
CREATE TRIGGER supply_chain_purchasing_returns_number
  BEFORE INSERT ON supply_chain_purchasing_returns
  FOR EACH ROW EXECUTE FUNCTION supply_chain_purchasing_number_return();

CREATE FUNCTION supply_chain_purchasing_stamp_return_event() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  NEW.occurred_at := clock_timestamp();
  RETURN NEW;
END $$;
CREATE TRIGGER supply_chain_purchasing_return_events_stamp
  BEFORE INSERT ON supply_chain_purchasing_return_events
  FOR EACH ROW EXECUTE FUNCTION supply_chain_purchasing_stamp_return_event();

CREATE FUNCTION supply_chain_purchasing_return_header_rules() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  IF NEW.tenant_id <> OLD.tenant_id OR NEW.company_id <> OLD.company_id
    OR NEW.return_number <> OLD.return_number OR NEW.order_id <> OLD.order_id
    OR NEW.created_by_user_id <> OLD.created_by_user_id
    OR NEW.created_by_impersonator_id IS DISTINCT FROM OLD.created_by_impersonator_id THEN
    RAISE EXCEPTION 'a purchase return keeps its company, number, order and creator'
      USING ERRCODE = 'restrict_violation';
  END IF;
  IF OLD.status = 'draft' THEN
    IF NEW.status = OLD.status OR NEW.status IN ('submitted', 'cancelled') THEN
      RETURN NEW;
    END IF;
    RAISE EXCEPTION 'a purchase return does not go from draft to %', NEW.status
      USING ERRCODE = 'restrict_violation';
  END IF;
  IF NEW.reason IS DISTINCT FROM OLD.reason THEN
    RAISE EXCEPTION 'purchase return % is %: its reason is fixed', OLD.id, OLD.status
      USING ERRCODE = 'restrict_violation';
  END IF;
  IF OLD.status = 'submitted' AND NEW.status IN ('posted', 'cancelled') THEN
    RETURN NEW;
  END IF;
  RAISE EXCEPTION 'purchase return % is %: that action no longer applies', OLD.id, OLD.status
    USING ERRCODE = 'restrict_violation';
END $$;
CREATE TRIGGER supply_chain_purchasing_returns_header
  BEFORE UPDATE ON supply_chain_purchasing_returns
  FOR EACH ROW EXECUTE FUNCTION supply_chain_purchasing_return_header_rules();

CREATE FUNCTION supply_chain_purchasing_return_line_rules() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
  return_status varchar(20);
  subject_id bigint;
BEGIN
  IF TG_OP = 'DELETE' THEN
    subject_id := OLD.return_id;
  ELSE
    subject_id := NEW.return_id;
  END IF;
  SELECT status INTO return_status FROM supply_chain_purchasing_returns WHERE id = subject_id;
  IF return_status IS DISTINCT FROM 'draft' THEN
    RAISE EXCEPTION 'purchase return % is %: its lines are fixed', subject_id, return_status
      USING ERRCODE = 'restrict_violation';
  END IF;
  IF TG_OP = 'DELETE' THEN
    RETURN OLD;
  END IF;
  RETURN NEW;
END $$;
CREATE TRIGGER supply_chain_purchasing_return_lines_rules
  BEFORE INSERT OR UPDATE OR DELETE ON supply_chain_purchasing_return_lines
  FOR EACH ROW EXECUTE FUNCTION supply_chain_purchasing_return_line_rules();

CREATE FUNCTION supply_chain_purchasing_return_audited() RETURNS trigger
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
    SELECT 1 FROM supply_chain_purchasing_return_events
    WHERE return_id = NEW.id AND from_status IS NOT DISTINCT FROM previous
      AND to_status = NEW.status AND occurred_at >= now()
  ) THEN
    RAISE EXCEPTION 'purchase return % became % without a history row', NEW.id, NEW.status
      USING ERRCODE = 'check_violation';
  END IF;
  RETURN NULL;
END $$;
CREATE CONSTRAINT TRIGGER supply_chain_purchasing_returns_audited
  AFTER INSERT OR UPDATE ON supply_chain_purchasing_returns
  DEFERRABLE INITIALLY DEFERRED
  FOR EACH ROW EXECUTE FUNCTION supply_chain_purchasing_return_audited();

CREATE TRIGGER supply_chain_purchasing_returns_no_truncate
  BEFORE TRUNCATE ON supply_chain_purchasing_returns
  FOR EACH STATEMENT EXECUTE FUNCTION supply_chain_purchasing_refuse_change();
CREATE TRIGGER supply_chain_purchasing_return_lines_no_truncate
  BEFORE TRUNCATE ON supply_chain_purchasing_return_lines
  FOR EACH STATEMENT EXECUTE FUNCTION supply_chain_purchasing_refuse_change();
CREATE TRIGGER supply_chain_purchasing_return_events_no_truncate
  BEFORE TRUNCATE ON supply_chain_purchasing_return_events
  FOR EACH STATEMENT EXECUTE FUNCTION supply_chain_purchasing_refuse_change();
CREATE TRIGGER supply_chain_purchasing_returns_kept
  BEFORE DELETE ON supply_chain_purchasing_returns
  FOR EACH ROW EXECUTE FUNCTION supply_chain_purchasing_refuse_change();
CREATE TRIGGER supply_chain_purchasing_return_events_kept
  BEFORE DELETE ON supply_chain_purchasing_return_events
  FOR EACH ROW EXECUTE FUNCTION supply_chain_purchasing_refuse_change();

ALTER TABLE supply_chain_purchasing_order_lines
  ADD COLUMN price_agreement_id bigint,
  ADD CONSTRAINT supply_chain_purchasing_order_lines_agreement_fkey
    FOREIGN KEY (price_agreement_id, company_id)
    REFERENCES supply_chain_purchasing_price_agreements (id, company_id) ON DELETE RESTRICT;

ALTER TABLE supply_chain_purchasing_requests
  ADD COLUMN custom_fields jsonb NOT NULL DEFAULT '{}'::jsonb,
  ADD CONSTRAINT supply_chain_purchasing_requests_custom_fields_object
    CHECK (jsonb_typeof(custom_fields) = 'object'),
  ADD COLUMN search_vector tsvector
    GENERATED ALWAYS AS (
      to_tsvector('simple', coalesce(title, '') || ' ' || coalesce(justification, ''))
    ) STORED,
  ADD COLUMN custom_search_vector tsvector
    GENERATED ALWAYS AS (jsonb_to_tsvector('simple', custom_fields, '["string"]')) STORED;
CREATE INDEX supply_chain_purchasing_requests_custom_fields_idx
  ON supply_chain_purchasing_requests USING gin (custom_fields jsonb_path_ops);
CREATE INDEX supply_chain_purchasing_requests_search
  ON supply_chain_purchasing_requests USING gin (search_vector);
CREATE INDEX supply_chain_purchasing_requests_custom_search
  ON supply_chain_purchasing_requests USING gin (custom_search_vector);

ALTER TABLE supply_chain_purchasing_orders
  ADD COLUMN custom_fields jsonb NOT NULL DEFAULT '{}'::jsonb,
  ADD CONSTRAINT supply_chain_purchasing_orders_custom_fields_object
    CHECK (jsonb_typeof(custom_fields) = 'object'),
  ADD COLUMN search_vector tsvector
    GENERATED ALWAYS AS (
      to_tsvector('simple', coalesce(reference, '') || ' ' || coalesce(notes, ''))
    ) STORED,
  ADD COLUMN custom_search_vector tsvector
    GENERATED ALWAYS AS (jsonb_to_tsvector('simple', custom_fields, '["string"]')) STORED;
CREATE INDEX supply_chain_purchasing_orders_custom_fields_idx
  ON supply_chain_purchasing_orders USING gin (custom_fields jsonb_path_ops);
CREATE INDEX supply_chain_purchasing_orders_search
  ON supply_chain_purchasing_orders USING gin (search_vector);
CREATE INDEX supply_chain_purchasing_orders_custom_search
  ON supply_chain_purchasing_orders USING gin (custom_search_vector);
