-- Supply Chain Warehouse slice 1: two-step transfer orders, partial shipments
-- with per-lot allocations through an in-transit location, partial receipts,
-- short-close transit variances and append-only lifecycle events.

CREATE TABLE supply_chain_warehouse_transfer_orders (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  transfer_number bigint NOT NULL,
  status varchar(24) NOT NULL DEFAULT 'draft',
  source_location_code varchar(64) NOT NULL,
  destination_location_code varchar(64) NOT NULL,
  in_transit_location_code varchar(64),
  expected_ship_on date,
  expected_receive_on date,
  reference varchar(100),
  notes varchar(1000),
  close_reason varchar(500),
  cancel_reason varchar(500),
  created_by_user_id bigint NOT NULL,
  created_by_impersonator_id bigint,
  first_shipped_at timestamptz,
  received_at timestamptz,
  closed_by_user_id bigint,
  closed_by_impersonator_id bigint,
  closed_at timestamptz,
  cancelled_by_user_id bigint,
  cancelled_by_impersonator_id bigint,
  cancelled_at timestamptz,
  rule_revision integer NOT NULL DEFAULT 1,
  search_vector tsvector GENERATED ALWAYS AS (
    setweight(to_tsvector('simple', 'TO-' || transfer_number::text || ' ' || transfer_number::text), 'A')
    || setweight(to_tsvector('simple', source_location_code || ' ' || destination_location_code || ' ' || coalesce(in_transit_location_code, '')), 'B')
    || setweight(to_tsvector('simple', coalesce(reference, '') || ' ' || coalesce(notes, '')), 'C')
  ) STORED,
  created_at timestamptz NOT NULL DEFAULT now(),
  updated_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT supply_chain_warehouse_orders_id_company_unique UNIQUE (id, company_id),
  CONSTRAINT supply_chain_warehouse_orders_company_number_unique UNIQUE (company_id, transfer_number),
  CONSTRAINT supply_chain_warehouse_orders_number_positive CHECK (transfer_number > 0),
  CONSTRAINT supply_chain_warehouse_orders_revision_positive CHECK (rule_revision > 0),
  CONSTRAINT supply_chain_warehouse_orders_status CHECK (
    status IN (
      'draft',
      'partially_shipped',
      'in_transit',
      'partially_received',
      'received',
      'closed',
      'cancelled'
    )
  ),
  CONSTRAINT supply_chain_warehouse_orders_source_code CHECK (
    source_location_code = upper(btrim(source_location_code))
    AND char_length(source_location_code) BETWEEN 1 AND 64
  ),
  CONSTRAINT supply_chain_warehouse_orders_destination_code CHECK (
    destination_location_code = upper(btrim(destination_location_code))
    AND char_length(destination_location_code) BETWEEN 1 AND 64
  ),
  CONSTRAINT supply_chain_warehouse_orders_in_transit_code CHECK (
    in_transit_location_code IS NULL OR (
      in_transit_location_code = upper(btrim(in_transit_location_code))
      AND char_length(in_transit_location_code) BETWEEN 1 AND 64
    )
  ),
  CONSTRAINT supply_chain_warehouse_orders_distinct_endpoints CHECK (
    source_location_code <> destination_location_code
  ),
  CONSTRAINT supply_chain_warehouse_orders_distinct_in_transit CHECK (
    in_transit_location_code IS NULL OR (
      in_transit_location_code <> source_location_code
      AND in_transit_location_code <> destination_location_code
    )
  ),
  CONSTRAINT supply_chain_warehouse_orders_lifecycle CHECK (
    (status = 'draft'
      AND first_shipped_at IS NULL AND received_at IS NULL
      AND closed_by_user_id IS NULL AND closed_by_impersonator_id IS NULL AND closed_at IS NULL AND close_reason IS NULL
      AND cancelled_by_user_id IS NULL AND cancelled_by_impersonator_id IS NULL AND cancelled_at IS NULL AND cancel_reason IS NULL)
    OR (status IN ('partially_shipped', 'in_transit')
      AND in_transit_location_code IS NOT NULL AND first_shipped_at IS NOT NULL
      AND received_at IS NULL AND closed_at IS NULL AND close_reason IS NULL
      AND cancelled_at IS NULL AND cancel_reason IS NULL)
    OR (status = 'partially_received'
      AND in_transit_location_code IS NOT NULL AND first_shipped_at IS NOT NULL
      AND received_at IS NOT NULL AND closed_at IS NULL AND close_reason IS NULL
      AND cancelled_at IS NULL AND cancel_reason IS NULL)
    OR (status = 'received'
      AND in_transit_location_code IS NOT NULL AND first_shipped_at IS NOT NULL
      AND received_at IS NOT NULL AND closed_at IS NULL AND close_reason IS NULL
      AND cancelled_at IS NULL AND cancel_reason IS NULL)
    OR (status = 'closed'
      AND in_transit_location_code IS NOT NULL AND first_shipped_at IS NOT NULL
      AND closed_by_user_id IS NOT NULL AND closed_at IS NOT NULL AND close_reason IS NOT NULL
      AND cancelled_at IS NULL AND cancel_reason IS NULL)
    OR (status = 'cancelled'
      AND first_shipped_at IS NULL AND received_at IS NULL
      AND closed_at IS NULL AND close_reason IS NULL
      AND cancelled_by_user_id IS NOT NULL AND cancelled_at IS NOT NULL AND cancel_reason IS NOT NULL)
  )
);

CREATE INDEX supply_chain_warehouse_orders_tenant_company_status_idx
  ON supply_chain_warehouse_transfer_orders (tenant_id, company_id, status);
CREATE INDEX supply_chain_warehouse_orders_search_idx
  ON supply_chain_warehouse_transfer_orders USING gin (search_vector);

CREATE TABLE supply_chain_warehouse_transfer_order_lines (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  transfer_order_id bigint NOT NULL,
  line_number integer NOT NULL,
  item_ref varchar(100) NOT NULL,
  description varchar(500),
  unit varchar(32) NOT NULL,
  ordered_quantity numeric(20, 4) NOT NULL,
  shipped_quantity numeric(20, 4) NOT NULL DEFAULT 0,
  received_quantity numeric(20, 4) NOT NULL DEFAULT 0,
  transit_variance_quantity numeric(20, 4) NOT NULL DEFAULT 0,
  CONSTRAINT supply_chain_warehouse_order_lines_id_company_unique UNIQUE (id, company_id),
  CONSTRAINT supply_chain_warehouse_order_lines_order_fkey
    FOREIGN KEY (transfer_order_id, company_id)
    REFERENCES supply_chain_warehouse_transfer_orders (id, company_id) ON DELETE RESTRICT,
  CONSTRAINT supply_chain_warehouse_order_lines_order_line_unique UNIQUE (transfer_order_id, line_number),
  CONSTRAINT supply_chain_warehouse_order_lines_line_positive CHECK (line_number > 0),
  CONSTRAINT supply_chain_warehouse_order_lines_item_ref CHECK (char_length(btrim(item_ref)) BETWEEN 1 AND 100),
  CONSTRAINT supply_chain_warehouse_order_lines_unit CHECK (char_length(btrim(unit)) BETWEEN 1 AND 32),
  CONSTRAINT supply_chain_warehouse_order_lines_ordered_positive CHECK (ordered_quantity > 0),
  CONSTRAINT supply_chain_warehouse_order_lines_quantities CHECK (
    shipped_quantity >= 0
    AND shipped_quantity <= ordered_quantity
    AND received_quantity >= 0
    AND transit_variance_quantity >= 0
    AND received_quantity + transit_variance_quantity <= shipped_quantity
  )
);

CREATE INDEX supply_chain_warehouse_order_lines_order_idx
  ON supply_chain_warehouse_transfer_order_lines (transfer_order_id, line_number);

CREATE TABLE supply_chain_warehouse_transfer_shipments (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  transfer_order_id bigint NOT NULL,
  shipment_number integer NOT NULL,
  shipped_on date NOT NULL,
  source_location_code varchar(64) NOT NULL,
  in_transit_location_code varchar(64) NOT NULL,
  carrier_reference varchar(100),
  notes varchar(1000),
  shipped_by_user_id bigint NOT NULL,
  shipped_by_impersonator_id bigint,
  shipped_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT supply_chain_warehouse_shipments_id_company_unique UNIQUE (id, company_id),
  CONSTRAINT supply_chain_warehouse_shipments_order_fkey
    FOREIGN KEY (transfer_order_id, company_id)
    REFERENCES supply_chain_warehouse_transfer_orders (id, company_id) ON DELETE RESTRICT,
  CONSTRAINT supply_chain_warehouse_shipments_order_number_unique UNIQUE (transfer_order_id, shipment_number),
  CONSTRAINT supply_chain_warehouse_shipments_number_positive CHECK (shipment_number > 0)
);

CREATE INDEX supply_chain_warehouse_shipments_order_idx
  ON supply_chain_warehouse_transfer_shipments (transfer_order_id, shipment_number);

CREATE TABLE supply_chain_warehouse_transfer_shipment_lines (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  shipment_id bigint NOT NULL,
  transfer_order_id bigint NOT NULL,
  transfer_order_line_id bigint NOT NULL,
  line_number integer NOT NULL,
  item_ref varchar(100) NOT NULL,
  unit varchar(32) NOT NULL,
  lot_code varchar(255),
  shipped_quantity numeric(20, 4) NOT NULL,
  received_quantity numeric(20, 4) NOT NULL DEFAULT 0,
  transit_variance_quantity numeric(20, 4) NOT NULL DEFAULT 0,
  CONSTRAINT supply_chain_warehouse_shipment_lines_id_company_unique UNIQUE (id, company_id),
  CONSTRAINT supply_chain_warehouse_shipment_lines_shipment_fkey
    FOREIGN KEY (shipment_id, company_id)
    REFERENCES supply_chain_warehouse_transfer_shipments (id, company_id) ON DELETE RESTRICT,
  CONSTRAINT supply_chain_warehouse_shipment_lines_order_fkey
    FOREIGN KEY (transfer_order_id, company_id)
    REFERENCES supply_chain_warehouse_transfer_orders (id, company_id) ON DELETE RESTRICT,
  CONSTRAINT supply_chain_warehouse_shipment_lines_order_line_fkey
    FOREIGN KEY (transfer_order_line_id, company_id)
    REFERENCES supply_chain_warehouse_transfer_order_lines (id, company_id) ON DELETE RESTRICT,
  CONSTRAINT supply_chain_warehouse_shipment_lines_unique UNIQUE (shipment_id, line_number),
  CONSTRAINT supply_chain_warehouse_shipment_lines_line_positive CHECK (line_number > 0),
  CONSTRAINT supply_chain_warehouse_shipment_lines_lot CHECK (lot_code IS NULL OR char_length(btrim(lot_code)) BETWEEN 1 AND 255),
  CONSTRAINT supply_chain_warehouse_shipment_lines_quantities CHECK (
    shipped_quantity > 0
    AND received_quantity >= 0
    AND transit_variance_quantity >= 0
    AND received_quantity + transit_variance_quantity <= shipped_quantity
  )
);

CREATE INDEX supply_chain_warehouse_shipment_lines_order_idx
  ON supply_chain_warehouse_transfer_shipment_lines (transfer_order_id, id);
CREATE INDEX supply_chain_warehouse_shipment_lines_in_transit_idx
  ON supply_chain_warehouse_transfer_shipment_lines (tenant_id, company_id)
  WHERE shipped_quantity > received_quantity + transit_variance_quantity;

CREATE TABLE supply_chain_warehouse_transfer_receipts (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  transfer_order_id bigint NOT NULL,
  receipt_number integer NOT NULL,
  received_on date NOT NULL,
  in_transit_location_code varchar(64) NOT NULL,
  destination_location_code varchar(64) NOT NULL,
  notes varchar(1000),
  received_by_user_id bigint NOT NULL,
  received_by_impersonator_id bigint,
  received_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT supply_chain_warehouse_receipts_id_company_unique UNIQUE (id, company_id),
  CONSTRAINT supply_chain_warehouse_receipts_order_fkey
    FOREIGN KEY (transfer_order_id, company_id)
    REFERENCES supply_chain_warehouse_transfer_orders (id, company_id) ON DELETE RESTRICT,
  CONSTRAINT supply_chain_warehouse_receipts_order_number_unique UNIQUE (transfer_order_id, receipt_number),
  CONSTRAINT supply_chain_warehouse_receipts_number_positive CHECK (receipt_number > 0)
);

CREATE INDEX supply_chain_warehouse_receipts_order_idx
  ON supply_chain_warehouse_transfer_receipts (transfer_order_id, receipt_number);

CREATE TABLE supply_chain_warehouse_transfer_receipt_lines (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  receipt_id bigint NOT NULL,
  transfer_order_id bigint NOT NULL,
  transfer_order_line_id bigint NOT NULL,
  shipment_id bigint NOT NULL,
  shipment_line_id bigint NOT NULL,
  line_number integer NOT NULL,
  item_ref varchar(100) NOT NULL,
  unit varchar(32) NOT NULL,
  lot_code varchar(255),
  received_quantity numeric(20, 4) NOT NULL,
  CONSTRAINT supply_chain_warehouse_receipt_lines_receipt_fkey
    FOREIGN KEY (receipt_id, company_id)
    REFERENCES supply_chain_warehouse_transfer_receipts (id, company_id) ON DELETE RESTRICT,
  CONSTRAINT supply_chain_warehouse_receipt_lines_order_fkey
    FOREIGN KEY (transfer_order_id, company_id)
    REFERENCES supply_chain_warehouse_transfer_orders (id, company_id) ON DELETE RESTRICT,
  CONSTRAINT supply_chain_warehouse_receipt_lines_order_line_fkey
    FOREIGN KEY (transfer_order_line_id, company_id)
    REFERENCES supply_chain_warehouse_transfer_order_lines (id, company_id) ON DELETE RESTRICT,
  CONSTRAINT supply_chain_warehouse_receipt_lines_shipment_fkey
    FOREIGN KEY (shipment_id, company_id)
    REFERENCES supply_chain_warehouse_transfer_shipments (id, company_id) ON DELETE RESTRICT,
  CONSTRAINT supply_chain_warehouse_receipt_lines_shipment_line_fkey
    FOREIGN KEY (shipment_line_id, company_id)
    REFERENCES supply_chain_warehouse_transfer_shipment_lines (id, company_id) ON DELETE RESTRICT,
  CONSTRAINT supply_chain_warehouse_receipt_lines_unique UNIQUE (receipt_id, line_number),
  CONSTRAINT supply_chain_warehouse_receipt_lines_line_positive CHECK (line_number > 0),
  CONSTRAINT supply_chain_warehouse_receipt_lines_quantity_positive CHECK (received_quantity > 0)
);

CREATE INDEX supply_chain_warehouse_receipt_lines_receipt_idx
  ON supply_chain_warehouse_transfer_receipt_lines (receipt_id, line_number);

CREATE TABLE supply_chain_warehouse_transfer_events (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  transfer_order_id bigint NOT NULL,
  from_status varchar(24),
  to_status varchar(24) NOT NULL,
  actor_user_id bigint NOT NULL,
  actor_impersonator_id bigint,
  reason varchar(500),
  occurred_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT supply_chain_warehouse_events_order_fkey
    FOREIGN KEY (transfer_order_id, company_id)
    REFERENCES supply_chain_warehouse_transfer_orders (id, company_id) ON DELETE RESTRICT
);

CREATE INDEX supply_chain_warehouse_events_order_idx
  ON supply_chain_warehouse_transfer_events (transfer_order_id, id);

CREATE FUNCTION supply_chain_warehouse_refuse_change() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  RAISE EXCEPTION 'supply chain warehouse keeps % rows: % is refused', TG_TABLE_NAME, TG_OP
    USING ERRCODE = 'restrict_violation';
END
$$;

CREATE FUNCTION supply_chain_warehouse_stamp() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  NEW.occurred_at := clock_timestamp();
  RETURN NEW;
END
$$;

CREATE FUNCTION supply_chain_warehouse_number_order() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  IF NEW.status <> 'draft' THEN
    RAISE EXCEPTION 'a new transfer order starts as a draft' USING ERRCODE = 'restrict_violation';
  END IF;
  NEW.transfer_number := COALESCE(
    (SELECT max(transfer_number) FROM supply_chain_warehouse_transfer_orders
     WHERE company_id = NEW.company_id), 0) + 1;
  RETURN NEW;
END
$$;

CREATE FUNCTION supply_chain_warehouse_number_shipment() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
  order_status varchar(24);
BEGIN
  SELECT status INTO order_status
  FROM supply_chain_warehouse_transfer_orders
  WHERE id = NEW.transfer_order_id AND company_id = NEW.company_id;
  IF order_status NOT IN ('draft', 'partially_shipped', 'partially_received') THEN
    RAISE EXCEPTION 'transfer order % cannot accept a shipment in status %', NEW.transfer_order_id, order_status
      USING ERRCODE = 'restrict_violation';
  END IF;
  NEW.shipment_number := COALESCE(
    (SELECT max(shipment_number) FROM supply_chain_warehouse_transfer_shipments
     WHERE transfer_order_id = NEW.transfer_order_id), 0) + 1;
  NEW.shipped_at := clock_timestamp();
  RETURN NEW;
END
$$;

CREATE FUNCTION supply_chain_warehouse_number_receipt() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
  order_status varchar(24);
BEGIN
  SELECT status INTO order_status
  FROM supply_chain_warehouse_transfer_orders
  WHERE id = NEW.transfer_order_id AND company_id = NEW.company_id;
  IF order_status NOT IN ('partially_shipped', 'in_transit', 'partially_received') THEN
    RAISE EXCEPTION 'transfer order % cannot accept a receipt in status %', NEW.transfer_order_id, order_status
      USING ERRCODE = 'restrict_violation';
  END IF;
  NEW.receipt_number := COALESCE(
    (SELECT max(receipt_number) FROM supply_chain_warehouse_transfer_receipts
     WHERE transfer_order_id = NEW.transfer_order_id), 0) + 1;
  NEW.received_at := clock_timestamp();
  RETURN NEW;
END
$$;

CREATE FUNCTION supply_chain_warehouse_order_rules() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  IF NEW.tenant_id <> OLD.tenant_id OR NEW.company_id <> OLD.company_id
    OR NEW.transfer_number <> OLD.transfer_number
    OR NEW.created_by_user_id <> OLD.created_by_user_id
    OR NEW.created_by_impersonator_id IS DISTINCT FROM OLD.created_by_impersonator_id
    OR NEW.created_at <> OLD.created_at THEN
    RAISE EXCEPTION 'a transfer order keeps its company, number and creator'
      USING ERRCODE = 'restrict_violation';
  END IF;
  IF (OLD.status <> 'draft' OR NEW.status <> 'draft')
    AND OLD.in_transit_location_code IS NOT NULL
    AND NEW.in_transit_location_code IS DISTINCT FROM OLD.in_transit_location_code THEN
    RAISE EXCEPTION 'a transfer order keeps its in-transit location once set'
      USING ERRCODE = 'restrict_violation';
  END IF;
  IF OLD.status <> 'draft' THEN
    IF NEW.source_location_code <> OLD.source_location_code
      OR NEW.destination_location_code <> OLD.destination_location_code
      OR NEW.expected_ship_on IS DISTINCT FROM OLD.expected_ship_on
      OR NEW.expected_receive_on IS DISTINCT FROM OLD.expected_receive_on
      OR NEW.reference IS DISTINCT FROM OLD.reference
      OR NEW.notes IS DISTINCT FROM OLD.notes THEN
      RAISE EXCEPTION 'a transfer order cannot edit draft fields after leaving draft'
        USING ERRCODE = 'restrict_violation';
    END IF;
  END IF;
  IF NEW.status <> OLD.status THEN
    IF (OLD.status, NEW.status) NOT IN (
      ('draft', 'partially_shipped'),
      ('draft', 'in_transit'),
      ('draft', 'cancelled'),
      ('partially_shipped', 'partially_shipped'),
      ('partially_shipped', 'in_transit'),
      ('partially_shipped', 'partially_received'),
      ('partially_shipped', 'closed'),
      ('in_transit', 'partially_received'),
      ('in_transit', 'received'),
      ('in_transit', 'closed'),
      ('partially_received', 'partially_received'),
      ('partially_received', 'received'),
      ('partially_received', 'closed')
    ) THEN
      RAISE EXCEPTION 'a transfer order does not go from % to %', OLD.status, NEW.status
        USING ERRCODE = 'restrict_violation';
    END IF;
  ELSIF OLD.status IN ('received', 'closed', 'cancelled') THEN
    RAISE EXCEPTION 'transfer order % is %: it is fixed', OLD.id, OLD.status
      USING ERRCODE = 'restrict_violation';
  END IF;
  RETURN NEW;
END
$$;

CREATE FUNCTION supply_chain_warehouse_order_line_rules() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
  order_status varchar(24);
  subject_id bigint;
BEGIN
  IF TG_OP = 'DELETE' THEN
    subject_id := OLD.transfer_order_id;
  ELSE
    subject_id := NEW.transfer_order_id;
  END IF;
  SELECT status INTO order_status FROM supply_chain_warehouse_transfer_orders WHERE id = subject_id;
  IF TG_OP = 'DELETE' THEN
    IF order_status IS DISTINCT FROM 'draft' THEN
      RAISE EXCEPTION 'transfer order % is %: lines cannot be deleted', subject_id, order_status
        USING ERRCODE = 'restrict_violation';
    END IF;
    RETURN OLD;
  END IF;
  IF TG_OP = 'INSERT' THEN
    IF order_status IS DISTINCT FROM 'draft' THEN
      RAISE EXCEPTION 'transfer order % is %: lines cannot be added', subject_id, order_status
        USING ERRCODE = 'restrict_violation';
    END IF;
    IF NEW.shipped_quantity <> 0 OR NEW.received_quantity <> 0 OR NEW.transit_variance_quantity <> 0 THEN
      RAISE EXCEPTION 'a new transfer order line starts unshipped and unreceived'
        USING ERRCODE = 'restrict_violation';
    END IF;
    RETURN NEW;
  END IF;
  IF TG_OP = 'UPDATE' THEN
    IF NEW.tenant_id <> OLD.tenant_id OR NEW.company_id <> OLD.company_id
      OR NEW.transfer_order_id <> OLD.transfer_order_id THEN
      RAISE EXCEPTION 'a transfer order line keeps its transfer order'
        USING ERRCODE = 'restrict_violation';
    END IF;
    IF order_status IS DISTINCT FROM 'draft' THEN
      IF NEW.line_number <> OLD.line_number
        OR NEW.item_ref <> OLD.item_ref
        OR NEW.description IS DISTINCT FROM OLD.description
        OR NEW.unit <> OLD.unit
        OR NEW.ordered_quantity <> OLD.ordered_quantity THEN
        RAISE EXCEPTION 'transfer order % is %: ordered line fields are fixed', subject_id, order_status
          USING ERRCODE = 'restrict_violation';
      END IF;
      IF NEW.shipped_quantity < OLD.shipped_quantity
        OR NEW.received_quantity < OLD.received_quantity
        OR NEW.transit_variance_quantity < OLD.transit_variance_quantity THEN
        RAISE EXCEPTION 'transfer order line quantities cannot decrease'
          USING ERRCODE = 'restrict_violation';
      END IF;
    END IF;
  END IF;
  RETURN NEW;
END
$$;

CREATE FUNCTION supply_chain_warehouse_shipment_line_rules() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  IF NEW.tenant_id <> OLD.tenant_id OR NEW.company_id <> OLD.company_id
    OR NEW.shipment_id <> OLD.shipment_id
    OR NEW.transfer_order_id <> OLD.transfer_order_id
    OR NEW.transfer_order_line_id <> OLD.transfer_order_line_id
    OR NEW.line_number <> OLD.line_number
    OR NEW.item_ref <> OLD.item_ref
    OR NEW.unit <> OLD.unit
    OR NEW.lot_code IS DISTINCT FROM OLD.lot_code
    OR NEW.shipped_quantity <> OLD.shipped_quantity THEN
    RAISE EXCEPTION 'a shipment line keeps its shipped identity and quantity'
      USING ERRCODE = 'restrict_violation';
  END IF;
  IF NEW.received_quantity < OLD.received_quantity
    OR NEW.transit_variance_quantity < OLD.transit_variance_quantity THEN
    RAISE EXCEPTION 'shipment line received and variance quantities cannot decrease'
      USING ERRCODE = 'restrict_violation';
  END IF;
  RETURN NEW;
END
$$;

CREATE FUNCTION supply_chain_warehouse_check_commit() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
  expected_from varchar(24);
  in_transit_left integer;
BEGIN
  IF TG_OP = 'INSERT' THEN
    expected_from := NULL;
  ELSE
    expected_from := OLD.status;
  END IF;
  IF TG_OP = 'INSERT' OR NEW.status IS DISTINCT FROM OLD.status THEN
    IF NOT EXISTS (
      SELECT 1 FROM supply_chain_warehouse_transfer_events
      WHERE transfer_order_id = NEW.id
        AND from_status IS NOT DISTINCT FROM expected_from
        AND to_status = NEW.status
    ) THEN
      RAISE EXCEPTION 'transfer order % transition to % requires a transfer event row', NEW.id, NEW.status
        USING ERRCODE = 'restrict_violation';
    END IF;
  END IF;
  IF NEW.status = 'closed' THEN
    SELECT count(*) INTO in_transit_left
    FROM supply_chain_warehouse_transfer_shipment_lines
    WHERE transfer_order_id = NEW.id
      AND shipped_quantity <> received_quantity + transit_variance_quantity;
    IF in_transit_left > 0 THEN
      RAISE EXCEPTION 'closed transfer order % still has % shipment line(s) in transit', NEW.id, in_transit_left
        USING ERRCODE = 'restrict_violation';
    END IF;
  END IF;
  RETURN NULL;
END
$$;

CREATE TRIGGER supply_chain_warehouse_orders_number
  BEFORE INSERT ON supply_chain_warehouse_transfer_orders
  FOR EACH ROW EXECUTE FUNCTION supply_chain_warehouse_number_order();
CREATE TRIGGER supply_chain_warehouse_orders_rules
  BEFORE UPDATE ON supply_chain_warehouse_transfer_orders
  FOR EACH ROW EXECUTE FUNCTION supply_chain_warehouse_order_rules();
CREATE TRIGGER supply_chain_warehouse_orders_keep
  BEFORE DELETE ON supply_chain_warehouse_transfer_orders
  FOR EACH ROW EXECUTE FUNCTION supply_chain_warehouse_refuse_change();
CREATE TRIGGER supply_chain_warehouse_orders_no_truncate
  BEFORE TRUNCATE ON supply_chain_warehouse_transfer_orders
  FOR EACH STATEMENT EXECUTE FUNCTION supply_chain_warehouse_refuse_change();
CREATE CONSTRAINT TRIGGER supply_chain_warehouse_orders_commit
  AFTER INSERT OR UPDATE ON supply_chain_warehouse_transfer_orders
  DEFERRABLE INITIALLY DEFERRED
  FOR EACH ROW EXECUTE FUNCTION supply_chain_warehouse_check_commit();

CREATE TRIGGER supply_chain_warehouse_order_lines_rules
  BEFORE INSERT OR UPDATE OR DELETE ON supply_chain_warehouse_transfer_order_lines
  FOR EACH ROW EXECUTE FUNCTION supply_chain_warehouse_order_line_rules();
CREATE TRIGGER supply_chain_warehouse_order_lines_no_truncate
  BEFORE TRUNCATE ON supply_chain_warehouse_transfer_order_lines
  FOR EACH STATEMENT EXECUTE FUNCTION supply_chain_warehouse_refuse_change();

CREATE TRIGGER supply_chain_warehouse_shipments_number
  BEFORE INSERT ON supply_chain_warehouse_transfer_shipments
  FOR EACH ROW EXECUTE FUNCTION supply_chain_warehouse_number_shipment();
CREATE TRIGGER supply_chain_warehouse_shipments_keep
  BEFORE UPDATE OR DELETE ON supply_chain_warehouse_transfer_shipments
  FOR EACH ROW EXECUTE FUNCTION supply_chain_warehouse_refuse_change();
CREATE TRIGGER supply_chain_warehouse_shipments_no_truncate
  BEFORE TRUNCATE ON supply_chain_warehouse_transfer_shipments
  FOR EACH STATEMENT EXECUTE FUNCTION supply_chain_warehouse_refuse_change();

CREATE TRIGGER supply_chain_warehouse_shipment_lines_rules
  BEFORE UPDATE ON supply_chain_warehouse_transfer_shipment_lines
  FOR EACH ROW EXECUTE FUNCTION supply_chain_warehouse_shipment_line_rules();
CREATE TRIGGER supply_chain_warehouse_shipment_lines_keep
  BEFORE DELETE ON supply_chain_warehouse_transfer_shipment_lines
  FOR EACH ROW EXECUTE FUNCTION supply_chain_warehouse_refuse_change();
CREATE TRIGGER supply_chain_warehouse_shipment_lines_no_truncate
  BEFORE TRUNCATE ON supply_chain_warehouse_transfer_shipment_lines
  FOR EACH STATEMENT EXECUTE FUNCTION supply_chain_warehouse_refuse_change();

CREATE TRIGGER supply_chain_warehouse_receipts_number
  BEFORE INSERT ON supply_chain_warehouse_transfer_receipts
  FOR EACH ROW EXECUTE FUNCTION supply_chain_warehouse_number_receipt();
CREATE TRIGGER supply_chain_warehouse_receipts_keep
  BEFORE UPDATE OR DELETE ON supply_chain_warehouse_transfer_receipts
  FOR EACH ROW EXECUTE FUNCTION supply_chain_warehouse_refuse_change();
CREATE TRIGGER supply_chain_warehouse_receipts_no_truncate
  BEFORE TRUNCATE ON supply_chain_warehouse_transfer_receipts
  FOR EACH STATEMENT EXECUTE FUNCTION supply_chain_warehouse_refuse_change();

CREATE TRIGGER supply_chain_warehouse_receipt_lines_keep
  BEFORE UPDATE OR DELETE ON supply_chain_warehouse_transfer_receipt_lines
  FOR EACH ROW EXECUTE FUNCTION supply_chain_warehouse_refuse_change();
CREATE TRIGGER supply_chain_warehouse_receipt_lines_no_truncate
  BEFORE TRUNCATE ON supply_chain_warehouse_transfer_receipt_lines
  FOR EACH STATEMENT EXECUTE FUNCTION supply_chain_warehouse_refuse_change();

CREATE TRIGGER supply_chain_warehouse_events_stamp
  BEFORE INSERT ON supply_chain_warehouse_transfer_events
  FOR EACH ROW EXECUTE FUNCTION supply_chain_warehouse_stamp();
CREATE TRIGGER supply_chain_warehouse_events_keep
  BEFORE UPDATE OR DELETE ON supply_chain_warehouse_transfer_events
  FOR EACH ROW EXECUTE FUNCTION supply_chain_warehouse_refuse_change();
CREATE TRIGGER supply_chain_warehouse_events_no_truncate
  BEFORE TRUNCATE ON supply_chain_warehouse_transfer_events
  FOR EACH STATEMENT EXECUTE FUNCTION supply_chain_warehouse_refuse_change();
