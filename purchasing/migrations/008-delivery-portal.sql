-- Purchasing 008: the external delivery and freight portal's records.
--
-- A forwarder is a party the company ships through, kept like a supplier:
-- its own Core organisation, a code fixed for good and deactivation as the
-- only retirement. A delivery notice (an advance shipping notice, ASN) is a
-- supplier's statement that goods are on the way against one purchase order;
-- a freight bill is a forwarder's charge for one assigned notice. Both carry
-- their own append-only history, and neither is ever deleted.
--
-- Rows of one company carry the `(id, company_id)` unique pair the composite
-- foreign keys need, so a notice can never name an order, supplier or
-- forwarder of another company, or a bill a notice of another company.

CREATE TABLE supply_chain_purchasing_forwarders (
  id bigserial PRIMARY KEY, tenant_id bigint NOT NULL, company_id bigint NOT NULL,
  code varchar(50) NOT NULL, name varchar(200) NOT NULL,
  contact_name varchar(200), email varchar(255), phone varchar(50),
  active boolean NOT NULL DEFAULT true,
  party_kind text, party_id bigint,
  inserted_at timestamp(0) NOT NULL, updated_at timestamp(0) NOT NULL,
  CONSTRAINT supply_chain_purchasing_forwarders_id_company_unique UNIQUE (id, company_id),
  CONSTRAINT supply_chain_purchasing_forwarders_company_code_unique UNIQUE (company_id, code),
  CONSTRAINT supply_chain_purchasing_forwarders_party_pair
    CHECK ((party_kind IS NULL) = (party_id IS NULL)),
  CONSTRAINT supply_chain_purchasing_forwarders_party_kind
    CHECK (party_kind IS NULL OR party_kind IN ('company', 'person'))
);

CREATE INDEX supply_chain_purchasing_forwarders_tenant_id_company_id_index
  ON supply_chain_purchasing_forwarders (tenant_id, company_id);
CREATE UNIQUE INDEX supply_chain_purchasing_forwarders_party_idx
  ON supply_chain_purchasing_forwarders (company_id, party_kind, party_id)
  WHERE party_id IS NOT NULL;

CREATE TABLE supply_chain_purchasing_delivery_notices (
  id bigserial PRIMARY KEY, tenant_id bigint NOT NULL, company_id bigint NOT NULL,
  order_id bigint NOT NULL,
  supplier_id bigint NOT NULL,
  forwarder_id bigint,
  notice_number bigint NOT NULL,
  status text NOT NULL DEFAULT 'draft'
    CHECK (status IN ('draft', 'submitted', 'accepted', 'rejected', 'cancelled')),
  reference varchar(100), expected_on date, notes varchar(1000),
  -- A private Media asset (the supplier's delivery note), never a URL.
  delivery_note_asset_id bigint,
  version bigint NOT NULL DEFAULT 1,
  submitted_at timestamp(0), decided_at timestamp(0), decision_reason varchar(1000),
  created_by_user_id bigint NOT NULL, created_by_impersonator_id bigint,
  decided_by_user_id bigint,
  inserted_at timestamp(0) NOT NULL, updated_at timestamp(0) NOT NULL,
  CONSTRAINT supply_chain_purchasing_delivery_notices_id_company_unique UNIQUE (id, company_id),
  CONSTRAINT supply_chain_purchasing_delivery_notices_company_number_unique
    UNIQUE (company_id, notice_number),
  CONSTRAINT supply_chain_purchasing_delivery_notices_order_fkey
    FOREIGN KEY (order_id, company_id)
    REFERENCES supply_chain_purchasing_orders (id, company_id) ON DELETE RESTRICT,
  CONSTRAINT supply_chain_purchasing_delivery_notices_supplier_fkey
    FOREIGN KEY (supplier_id, company_id)
    REFERENCES supply_chain_purchasing_suppliers (id, company_id) ON DELETE RESTRICT,
  CONSTRAINT supply_chain_purchasing_delivery_notices_forwarder_fkey
    FOREIGN KEY (forwarder_id, company_id)
    REFERENCES supply_chain_purchasing_forwarders (id, company_id) ON DELETE RESTRICT,
  CONSTRAINT supply_chain_purchasing_delivery_notices_number CHECK (notice_number > 0),
  CONSTRAINT supply_chain_purchasing_delivery_notices_decided
    CHECK ((status IN ('accepted', 'rejected')) = (decided_at IS NOT NULL))
);

CREATE INDEX supply_chain_purchasing_delivery_notices_order_index
  ON supply_chain_purchasing_delivery_notices (tenant_id, company_id, order_id, id);
CREATE INDEX supply_chain_purchasing_delivery_notices_supplier_index
  ON supply_chain_purchasing_delivery_notices (tenant_id, supplier_id, id);
CREATE INDEX supply_chain_purchasing_delivery_notices_forwarder_index
  ON supply_chain_purchasing_delivery_notices (tenant_id, forwarder_id, id)
  WHERE forwarder_id IS NOT NULL;

CREATE TABLE supply_chain_purchasing_delivery_notice_lines (
  id bigserial PRIMARY KEY, tenant_id bigint NOT NULL, company_id bigint NOT NULL,
  notice_id bigint NOT NULL,
  order_line_id bigint NOT NULL,
  quantity numeric(20, 4) NOT NULL,
  CONSTRAINT supply_chain_purchasing_delivery_notice_lines_notice_fkey
    FOREIGN KEY (notice_id, company_id)
    REFERENCES supply_chain_purchasing_delivery_notices (id, company_id) ON DELETE RESTRICT,
  CONSTRAINT supply_chain_purchasing_delivery_notice_lines_order_line_fkey
    FOREIGN KEY (order_line_id, company_id)
    REFERENCES supply_chain_purchasing_order_lines (id, company_id) ON DELETE RESTRICT,
  CONSTRAINT supply_chain_purchasing_delivery_notice_lines_quantity CHECK (quantity > 0),
  CONSTRAINT supply_chain_purchasing_delivery_notice_lines_once UNIQUE (notice_id, order_line_id)
);

CREATE INDEX supply_chain_purchasing_delivery_notice_lines_notice_index
  ON supply_chain_purchasing_delivery_notice_lines (tenant_id, notice_id, id);

CREATE TABLE supply_chain_purchasing_delivery_notice_events (
  id bigserial PRIMARY KEY, tenant_id bigint NOT NULL, company_id bigint NOT NULL,
  notice_id bigint NOT NULL,
  from_status text, to_status text NOT NULL,
  actor_user_id bigint NOT NULL, actor_impersonator_id bigint,
  reason varchar(1000),
  occurred_at timestamp(0) NOT NULL,
  CONSTRAINT supply_chain_purchasing_delivery_notice_events_notice_fkey
    FOREIGN KEY (notice_id, company_id)
    REFERENCES supply_chain_purchasing_delivery_notices (id, company_id) ON DELETE RESTRICT
);

CREATE INDEX supply_chain_purchasing_delivery_notice_events_notice_index
  ON supply_chain_purchasing_delivery_notice_events (tenant_id, notice_id, id);

CREATE TABLE supply_chain_purchasing_freight_bills (
  id bigserial PRIMARY KEY, tenant_id bigint NOT NULL, company_id bigint NOT NULL,
  notice_id bigint NOT NULL,
  forwarder_id bigint NOT NULL,
  bill_number bigint NOT NULL,
  currency_code varchar(3) NOT NULL,
  amount numeric(20, 4) NOT NULL,
  status text NOT NULL DEFAULT 'draft'
    CHECK (status IN ('draft', 'submitted', 'accepted', 'rejected')),
  reference varchar(100), notes varchar(1000),
  version bigint NOT NULL DEFAULT 1,
  submitted_at timestamp(0), decided_at timestamp(0), decision_reason varchar(1000),
  created_by_user_id bigint NOT NULL, created_by_impersonator_id bigint,
  decided_by_user_id bigint,
  inserted_at timestamp(0) NOT NULL, updated_at timestamp(0) NOT NULL,
  CONSTRAINT supply_chain_purchasing_freight_bills_id_company_unique UNIQUE (id, company_id),
  CONSTRAINT supply_chain_purchasing_freight_bills_company_number_unique
    UNIQUE (company_id, bill_number),
  CONSTRAINT supply_chain_purchasing_freight_bills_notice_fkey
    FOREIGN KEY (notice_id, company_id)
    REFERENCES supply_chain_purchasing_delivery_notices (id, company_id) ON DELETE RESTRICT,
  CONSTRAINT supply_chain_purchasing_freight_bills_forwarder_fkey
    FOREIGN KEY (forwarder_id, company_id)
    REFERENCES supply_chain_purchasing_forwarders (id, company_id) ON DELETE RESTRICT,
  CONSTRAINT supply_chain_purchasing_freight_bills_number CHECK (bill_number > 0),
  CONSTRAINT supply_chain_purchasing_freight_bills_currency
    CHECK (currency_code = upper(currency_code) AND currency_code ~ '^[A-Z]{3}$'),
  CONSTRAINT supply_chain_purchasing_freight_bills_amount CHECK (amount >= 0),
  CONSTRAINT supply_chain_purchasing_freight_bills_decided
    CHECK ((status IN ('accepted', 'rejected')) = (decided_at IS NOT NULL))
);

CREATE INDEX supply_chain_purchasing_freight_bills_notice_index
  ON supply_chain_purchasing_freight_bills (tenant_id, notice_id, id);
CREATE INDEX supply_chain_purchasing_freight_bills_forwarder_index
  ON supply_chain_purchasing_freight_bills (tenant_id, forwarder_id, id);

CREATE TABLE supply_chain_purchasing_freight_bill_events (
  id bigserial PRIMARY KEY, tenant_id bigint NOT NULL, company_id bigint NOT NULL,
  bill_id bigint NOT NULL,
  from_status text, to_status text NOT NULL,
  actor_user_id bigint NOT NULL, actor_impersonator_id bigint,
  reason varchar(1000),
  occurred_at timestamp(0) NOT NULL,
  CONSTRAINT supply_chain_purchasing_freight_bill_events_bill_fkey
    FOREIGN KEY (bill_id, company_id)
    REFERENCES supply_chain_purchasing_freight_bills (id, company_id) ON DELETE RESTRICT
);

CREATE INDEX supply_chain_purchasing_freight_bill_events_bill_index
  ON supply_chain_purchasing_freight_bill_events (tenant_id, bill_id, id);

-- The forwarders table reuses the module's identity guard, as every later
-- Purchasing table does: a row keeps its company and code, and nothing is
-- deleted.
CREATE TRIGGER supply_chain_purchasing_forwarders_kept
  BEFORE DELETE ON supply_chain_purchasing_forwarders
  FOR EACH ROW EXECUTE FUNCTION supply_chain_purchasing_refuse_change();
CREATE TRIGGER supply_chain_purchasing_forwarders_no_truncate
  BEFORE TRUNCATE ON supply_chain_purchasing_forwarders
  FOR EACH STATEMENT EXECUTE FUNCTION supply_chain_purchasing_refuse_change();
CREATE TRIGGER supply_chain_purchasing_forwarders_identity
  BEFORE UPDATE ON supply_chain_purchasing_forwarders
  FOR EACH ROW EXECUTE FUNCTION supply_chain_purchasing_keep_identity();

-- Notices, their lines and their history are kept. A notice's own facts and
-- status may change until it is decided; its lines only while it is a draft.
CREATE TRIGGER supply_chain_purchasing_delivery_notices_kept
  BEFORE DELETE ON supply_chain_purchasing_delivery_notices
  FOR EACH ROW EXECUTE FUNCTION supply_chain_purchasing_refuse_change();
CREATE TRIGGER supply_chain_purchasing_delivery_notices_no_truncate
  BEFORE TRUNCATE ON supply_chain_purchasing_delivery_notices
  FOR EACH STATEMENT EXECUTE FUNCTION supply_chain_purchasing_refuse_change();
CREATE TRIGGER supply_chain_purchasing_delivery_notice_lines_no_truncate
  BEFORE TRUNCATE ON supply_chain_purchasing_delivery_notice_lines
  FOR EACH STATEMENT EXECUTE FUNCTION supply_chain_purchasing_refuse_change();
CREATE TRIGGER supply_chain_purchasing_delivery_notice_events_kept
  BEFORE DELETE ON supply_chain_purchasing_delivery_notice_events
  FOR EACH ROW EXECUTE FUNCTION supply_chain_purchasing_refuse_change();
CREATE TRIGGER supply_chain_purchasing_delivery_notice_events_no_truncate
  BEFORE TRUNCATE ON supply_chain_purchasing_delivery_notice_events
  FOR EACH STATEMENT EXECUTE FUNCTION supply_chain_purchasing_refuse_change();
CREATE TRIGGER supply_chain_purchasing_delivery_notice_events_frozen
  BEFORE UPDATE ON supply_chain_purchasing_delivery_notice_events
  FOR EACH ROW EXECUTE FUNCTION supply_chain_purchasing_refuse_change();

CREATE TRIGGER supply_chain_purchasing_freight_bills_kept
  BEFORE DELETE ON supply_chain_purchasing_freight_bills
  FOR EACH ROW EXECUTE FUNCTION supply_chain_purchasing_refuse_change();
CREATE TRIGGER supply_chain_purchasing_freight_bills_no_truncate
  BEFORE TRUNCATE ON supply_chain_purchasing_freight_bills
  FOR EACH STATEMENT EXECUTE FUNCTION supply_chain_purchasing_refuse_change();
CREATE TRIGGER supply_chain_purchasing_freight_bill_events_kept
  BEFORE DELETE ON supply_chain_purchasing_freight_bill_events
  FOR EACH ROW EXECUTE FUNCTION supply_chain_purchasing_refuse_change();
CREATE TRIGGER supply_chain_purchasing_freight_bill_events_no_truncate
  BEFORE TRUNCATE ON supply_chain_purchasing_freight_bill_events
  FOR EACH STATEMENT EXECUTE FUNCTION supply_chain_purchasing_refuse_change();
CREATE TRIGGER supply_chain_purchasing_freight_bill_events_frozen
  BEFORE UPDATE ON supply_chain_purchasing_freight_bill_events
  FOR EACH ROW EXECUTE FUNCTION supply_chain_purchasing_refuse_change();

-- A delivery note's lines are fixed once the notice leaves draft, and a
-- decided notice never changes its status again.
CREATE FUNCTION supply_chain_purchasing_notice_lines_guard() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE notice_status text;
BEGIN
  SELECT status INTO notice_status
    FROM supply_chain_purchasing_delivery_notices
   WHERE id = COALESCE(NEW.notice_id, OLD.notice_id);
  IF notice_status IS DISTINCT FROM 'draft' THEN
    RAISE EXCEPTION 'a delivery notice keeps its lines once submitted'
      USING ERRCODE = 'restrict_violation';
  END IF;
  RETURN COALESCE(NEW, OLD);
END
$$;

CREATE TRIGGER supply_chain_purchasing_delivery_notice_lines_guard
  BEFORE INSERT OR UPDATE ON supply_chain_purchasing_delivery_notice_lines
  FOR EACH ROW EXECUTE FUNCTION supply_chain_purchasing_notice_lines_guard();

-- A draft's lines are replaced as a set, so DELETE is allowed only there.
CREATE FUNCTION supply_chain_purchasing_notice_lines_delete_guard() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE notice_status text;
BEGIN
  SELECT status INTO notice_status
    FROM supply_chain_purchasing_delivery_notices
   WHERE id = OLD.notice_id;
  IF notice_status IS DISTINCT FROM 'draft' THEN
    RAISE EXCEPTION 'a delivery notice keeps its lines once submitted'
      USING ERRCODE = 'restrict_violation';
  END IF;
  RETURN OLD;
END
$$;

CREATE TRIGGER supply_chain_purchasing_delivery_notice_lines_delete_guard
  BEFORE DELETE ON supply_chain_purchasing_delivery_notice_lines
  FOR EACH ROW EXECUTE FUNCTION supply_chain_purchasing_notice_lines_delete_guard();

CREATE FUNCTION supply_chain_purchasing_notice_status_guard() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  IF OLD.status IN ('accepted', 'rejected', 'cancelled') AND NEW.status <> OLD.status THEN
    RAISE EXCEPTION 'a decided delivery notice keeps its status'
      USING ERRCODE = 'restrict_violation';
  END IF;
  RETURN NEW;
END
$$;

CREATE TRIGGER supply_chain_purchasing_delivery_notices_status_guard
  BEFORE UPDATE ON supply_chain_purchasing_delivery_notices
  FOR EACH ROW EXECUTE FUNCTION supply_chain_purchasing_notice_status_guard();

CREATE FUNCTION supply_chain_purchasing_bill_status_guard() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  IF OLD.status IN ('accepted', 'rejected') AND NEW.status <> OLD.status THEN
    RAISE EXCEPTION 'a decided freight bill keeps its status'
      USING ERRCODE = 'restrict_violation';
  END IF;
  RETURN NEW;
END
$$;

CREATE TRIGGER supply_chain_purchasing_freight_bills_status_guard
  BEFORE UPDATE ON supply_chain_purchasing_freight_bills
  FOR EACH ROW EXECUTE FUNCTION supply_chain_purchasing_bill_status_guard();
