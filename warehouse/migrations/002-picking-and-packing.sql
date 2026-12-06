-- Supply Chain Warehouse slice 2: outbound picking lists, lot-allocated
-- partial/short picks, packing lists with packages and dimensions, and
-- Commerce confirmed sales order subscriber staging tables.

CREATE TABLE supply_chain_warehouse_sales_orders (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  sales_order_id bigint NOT NULL,
  sales_order_number varchar(64) NOT NULL,
  sales_order_revision integer NOT NULL,
  status varchar(24) NOT NULL DEFAULT 'confirmed',
  customer_kind varchar(24),
  customer_id bigint,
  customer_code varchar(64),
  part_count integer NOT NULL,
  parts_received integer NOT NULL DEFAULT 0,
  confirmed_at timestamptz NOT NULL DEFAULT now(),
  cancelled_at timestamptz,
  updated_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT supply_chain_warehouse_sales_orders_id_company_unique UNIQUE (id, company_id),
  CONSTRAINT supply_chain_warehouse_sales_orders_source_unique UNIQUE (tenant_id, company_id, sales_order_id),
  CONSTRAINT supply_chain_warehouse_sales_orders_status CHECK (status IN ('confirmed', 'cancelled')),
  CONSTRAINT supply_chain_warehouse_sales_orders_parts CHECK (part_count > 0 AND parts_received >= 0 AND parts_received <= part_count)
);

CREATE INDEX supply_chain_warehouse_sales_orders_company_status_idx
  ON supply_chain_warehouse_sales_orders (tenant_id, company_id, status);

CREATE TABLE supply_chain_warehouse_sales_order_lines (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  warehouse_sales_order_id bigint NOT NULL,
  sales_order_id bigint NOT NULL,
  line_number integer NOT NULL,
  event_id bigint NOT NULL,
  event_key varchar(200) NOT NULL,
  product_id bigint,
  item_ref varchar(100) NOT NULL,
  description varchar(500),
  unit varchar(32) NOT NULL,
  ordered_quantity numeric(20, 4) NOT NULL,
  CONSTRAINT supply_chain_warehouse_sales_order_lines_order_fkey
    FOREIGN KEY (warehouse_sales_order_id, company_id)
    REFERENCES supply_chain_warehouse_sales_orders (id, company_id) ON DELETE RESTRICT,
  CONSTRAINT supply_chain_warehouse_sales_order_lines_unique UNIQUE (warehouse_sales_order_id, line_number),
  CONSTRAINT supply_chain_warehouse_sales_order_lines_event_unique UNIQUE (tenant_id, event_id),
  CONSTRAINT supply_chain_warehouse_sales_order_lines_key_unique UNIQUE (tenant_id, event_key),
  CONSTRAINT supply_chain_warehouse_sales_order_lines_line_positive CHECK (line_number > 0),
  CONSTRAINT supply_chain_warehouse_sales_order_lines_qty_positive CHECK (ordered_quantity > 0)
);

CREATE INDEX supply_chain_warehouse_sales_order_lines_order_idx
  ON supply_chain_warehouse_sales_order_lines (warehouse_sales_order_id, line_number);

CREATE TABLE supply_chain_warehouse_picking_lists (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  picking_number bigint NOT NULL,
  status varchar(24) NOT NULL DEFAULT 'draft',
  warehouse_location_code varchar(64) NOT NULL,
  sales_order_id bigint,
  sales_order_number varchar(64),
  customer_kind varchar(24),
  customer_id bigint,
  customer_code varchar(64),
  reference varchar(100),
  notes varchar(1000),
  cancel_reason varchar(500),
  created_by_user_id bigint NOT NULL,
  created_by_impersonator_id bigint,
  picked_at timestamptz,
  packed_at timestamptz,
  cancelled_by_user_id bigint,
  cancelled_by_impersonator_id bigint,
  cancelled_at timestamptz,
  rule_revision integer NOT NULL DEFAULT 1,
  search_vector tsvector GENERATED ALWAYS AS (
    setweight(to_tsvector('simple', 'PKL-' || picking_number::text || ' ' || picking_number::text), 'A')
    || setweight(to_tsvector('simple', warehouse_location_code || ' ' || coalesce(sales_order_number, '') || ' ' || coalesce(customer_code, '')), 'B')
    || setweight(to_tsvector('simple', coalesce(reference, '') || ' ' || coalesce(notes, '')), 'C')
  ) STORED,
  created_at timestamptz NOT NULL DEFAULT now(),
  updated_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT supply_chain_warehouse_picking_lists_id_company_unique UNIQUE (id, company_id),
  CONSTRAINT supply_chain_warehouse_picking_lists_company_number_unique UNIQUE (company_id, picking_number),
  CONSTRAINT supply_chain_warehouse_picking_lists_number_positive CHECK (picking_number > 0),
  CONSTRAINT supply_chain_warehouse_picking_lists_revision_positive CHECK (rule_revision > 0),
  CONSTRAINT supply_chain_warehouse_picking_lists_status CHECK (
    status IN ('draft', 'in_progress', 'picked', 'packed', 'cancelled')
  ),
  CONSTRAINT supply_chain_warehouse_picking_lists_location CHECK (
    warehouse_location_code = upper(btrim(warehouse_location_code))
    AND char_length(warehouse_location_code) BETWEEN 1 AND 64
  ),
  CONSTRAINT supply_chain_warehouse_picking_lists_lifecycle CHECK (
    (status = 'draft'
      AND picked_at IS NULL AND packed_at IS NULL
      AND cancelled_by_user_id IS NULL AND cancelled_by_impersonator_id IS NULL AND cancelled_at IS NULL AND cancel_reason IS NULL)
    OR (status = 'in_progress'
      AND picked_at IS NULL AND packed_at IS NULL
      AND cancelled_at IS NULL AND cancel_reason IS NULL)
    OR (status = 'picked'
      AND picked_at IS NOT NULL AND packed_at IS NULL
      AND cancelled_at IS NULL AND cancel_reason IS NULL)
    OR (status = 'packed'
      AND picked_at IS NOT NULL AND packed_at IS NOT NULL
      AND cancelled_at IS NULL AND cancel_reason IS NULL)
    OR (status = 'cancelled'
      AND packed_at IS NULL
      AND cancelled_by_user_id IS NOT NULL AND cancelled_at IS NOT NULL AND cancel_reason IS NOT NULL)
  )
);

CREATE INDEX supply_chain_warehouse_picking_lists_company_status_idx
  ON supply_chain_warehouse_picking_lists (tenant_id, company_id, status);
CREATE INDEX supply_chain_warehouse_picking_lists_sales_order_idx
  ON supply_chain_warehouse_picking_lists (tenant_id, company_id, sales_order_id)
  WHERE sales_order_id IS NOT NULL;
CREATE INDEX supply_chain_warehouse_picking_lists_search_idx
  ON supply_chain_warehouse_picking_lists USING gin (search_vector);

CREATE TABLE supply_chain_warehouse_picking_list_lines (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  picking_list_id bigint NOT NULL,
  line_number integer NOT NULL,
  source_order_line_number integer,
  product_id bigint,
  item_ref varchar(100) NOT NULL,
  description varchar(500),
  unit varchar(32) NOT NULL,
  bin_code varchar(64),
  pick_sequence integer NOT NULL,
  requested_quantity numeric(20, 4) NOT NULL,
  picked_quantity numeric(20, 4) NOT NULL DEFAULT 0,
  short_quantity numeric(20, 4) NOT NULL DEFAULT 0,
  short_reason varchar(500),
  CONSTRAINT supply_chain_warehouse_picking_lines_id_company_unique UNIQUE (id, company_id),
  CONSTRAINT supply_chain_warehouse_picking_lines_list_fkey
    FOREIGN KEY (picking_list_id, company_id)
    REFERENCES supply_chain_warehouse_picking_lists (id, company_id) ON DELETE RESTRICT,
  CONSTRAINT supply_chain_warehouse_picking_lines_unique UNIQUE (picking_list_id, line_number),
  CONSTRAINT supply_chain_warehouse_picking_lines_line_positive CHECK (line_number > 0),
  CONSTRAINT supply_chain_warehouse_picking_lines_seq_positive CHECK (pick_sequence > 0),
  CONSTRAINT supply_chain_warehouse_picking_lines_bin CHECK (
    bin_code IS NULL OR (
      bin_code = upper(btrim(bin_code))
      AND char_length(bin_code) BETWEEN 1 AND 64
    )
  ),
  CONSTRAINT supply_chain_warehouse_picking_lines_item_ref CHECK (char_length(btrim(item_ref)) BETWEEN 1 AND 100),
  CONSTRAINT supply_chain_warehouse_picking_lines_unit CHECK (char_length(btrim(unit)) BETWEEN 1 AND 32),
  CONSTRAINT supply_chain_warehouse_picking_lines_requested_positive CHECK (requested_quantity > 0),
  CONSTRAINT supply_chain_warehouse_picking_lines_quantities CHECK (
    picked_quantity >= 0
    AND short_quantity >= 0
    AND picked_quantity + short_quantity <= requested_quantity
    AND ((short_quantity = 0 AND short_reason IS NULL) OR (short_quantity > 0 AND short_reason IS NOT NULL))
  )
);

CREATE INDEX supply_chain_warehouse_picking_lines_list_idx
  ON supply_chain_warehouse_picking_list_lines (picking_list_id, pick_sequence, line_number);

CREATE TABLE supply_chain_warehouse_picking_allocations (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  picking_list_id bigint NOT NULL,
  picking_list_line_id bigint NOT NULL,
  pick_number integer NOT NULL,
  line_number integer NOT NULL,
  item_ref varchar(100) NOT NULL,
  unit varchar(32) NOT NULL,
  lot_code varchar(255),
  picked_quantity numeric(20, 4) NOT NULL,
  packed_quantity numeric(20, 4) NOT NULL DEFAULT 0,
  picked_by_user_id bigint NOT NULL,
  picked_by_impersonator_id bigint,
  picked_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT supply_chain_warehouse_picking_allocs_id_company_unique UNIQUE (id, company_id),
  CONSTRAINT supply_chain_warehouse_picking_allocs_list_fkey
    FOREIGN KEY (picking_list_id, company_id)
    REFERENCES supply_chain_warehouse_picking_lists (id, company_id) ON DELETE RESTRICT,
  CONSTRAINT supply_chain_warehouse_picking_allocs_line_fkey
    FOREIGN KEY (picking_list_line_id, company_id)
    REFERENCES supply_chain_warehouse_picking_list_lines (id, company_id) ON DELETE RESTRICT,
  CONSTRAINT supply_chain_warehouse_picking_allocs_unique UNIQUE (picking_list_id, pick_number, line_number),
  CONSTRAINT supply_chain_warehouse_picking_allocs_numbers_positive CHECK (pick_number > 0 AND line_number > 0),
  CONSTRAINT supply_chain_warehouse_picking_allocs_lot CHECK (lot_code IS NULL OR char_length(btrim(lot_code)) BETWEEN 1 AND 255),
  CONSTRAINT supply_chain_warehouse_picking_allocs_quantities CHECK (
    picked_quantity > 0 AND packed_quantity >= 0 AND packed_quantity <= picked_quantity
  )
);

CREATE INDEX supply_chain_warehouse_picking_allocs_list_idx
  ON supply_chain_warehouse_picking_allocations (picking_list_id, pick_number, line_number);

CREATE TABLE supply_chain_warehouse_picking_events (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  picking_list_id bigint NOT NULL,
  from_status varchar(24),
  to_status varchar(24) NOT NULL,
  actor_user_id bigint NOT NULL,
  actor_impersonator_id bigint,
  reason varchar(500),
  occurred_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT supply_chain_warehouse_picking_events_list_fkey
    FOREIGN KEY (picking_list_id, company_id)
    REFERENCES supply_chain_warehouse_picking_lists (id, company_id) ON DELETE RESTRICT
);

CREATE INDEX supply_chain_warehouse_picking_events_list_idx
  ON supply_chain_warehouse_picking_events (picking_list_id, id);

CREATE TABLE supply_chain_warehouse_packing_lists (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  packing_number bigint NOT NULL,
  picking_list_id bigint NOT NULL,
  status varchar(24) NOT NULL DEFAULT 'draft',
  warehouse_location_code varchar(64) NOT NULL,
  sales_order_id bigint,
  sales_order_number varchar(64),
  customer_kind varchar(24),
  customer_id bigint,
  customer_code varchar(64),
  ship_to varchar(500),
  reference varchar(100),
  notes varchar(1000),
  cancel_reason varchar(500),
  created_by_user_id bigint NOT NULL,
  created_by_impersonator_id bigint,
  packed_by_user_id bigint,
  packed_by_impersonator_id bigint,
  packed_at timestamptz,
  cancelled_by_user_id bigint,
  cancelled_by_impersonator_id bigint,
  cancelled_at timestamptz,
  rule_revision integer NOT NULL DEFAULT 1,
  search_vector tsvector GENERATED ALWAYS AS (
    setweight(to_tsvector('simple', 'PKG-' || packing_number::text || ' ' || packing_number::text), 'A')
    || setweight(to_tsvector('simple', warehouse_location_code || ' ' || coalesce(sales_order_number, '') || ' ' || coalesce(customer_code, '')), 'B')
    || setweight(to_tsvector('simple', coalesce(reference, '') || ' ' || coalesce(notes, '')), 'C')
  ) STORED,
  created_at timestamptz NOT NULL DEFAULT now(),
  updated_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT supply_chain_warehouse_packing_lists_id_company_unique UNIQUE (id, company_id),
  CONSTRAINT supply_chain_warehouse_packing_lists_company_number_unique UNIQUE (company_id, packing_number),
  CONSTRAINT supply_chain_warehouse_packing_lists_picking_fkey
    FOREIGN KEY (picking_list_id, company_id)
    REFERENCES supply_chain_warehouse_picking_lists (id, company_id) ON DELETE RESTRICT,
  CONSTRAINT supply_chain_warehouse_packing_lists_number_positive CHECK (packing_number > 0),
  CONSTRAINT supply_chain_warehouse_packing_lists_revision_positive CHECK (rule_revision > 0),
  CONSTRAINT supply_chain_warehouse_packing_lists_status CHECK (status IN ('draft', 'packed', 'cancelled')),
  CONSTRAINT supply_chain_warehouse_packing_lists_location CHECK (
    warehouse_location_code = upper(btrim(warehouse_location_code))
    AND char_length(warehouse_location_code) BETWEEN 1 AND 64
  ),
  CONSTRAINT supply_chain_warehouse_packing_lists_lifecycle CHECK (
    (status = 'draft'
      AND packed_by_user_id IS NULL AND packed_by_impersonator_id IS NULL AND packed_at IS NULL
      AND cancelled_by_user_id IS NULL AND cancelled_by_impersonator_id IS NULL AND cancelled_at IS NULL AND cancel_reason IS NULL)
    OR (status = 'packed'
      AND packed_by_user_id IS NOT NULL AND packed_at IS NOT NULL
      AND cancelled_at IS NULL AND cancel_reason IS NULL)
    OR (status = 'cancelled'
      AND packed_at IS NULL
      AND cancelled_by_user_id IS NOT NULL AND cancelled_at IS NOT NULL AND cancel_reason IS NOT NULL)
  )
);

CREATE INDEX supply_chain_warehouse_packing_lists_company_status_idx
  ON supply_chain_warehouse_packing_lists (tenant_id, company_id, status);
CREATE INDEX supply_chain_warehouse_packing_lists_picking_idx
  ON supply_chain_warehouse_packing_lists (tenant_id, company_id, picking_list_id);
CREATE INDEX supply_chain_warehouse_packing_lists_search_idx
  ON supply_chain_warehouse_packing_lists USING gin (search_vector);

CREATE TABLE supply_chain_warehouse_packing_packages (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  packing_list_id bigint NOT NULL,
  package_number integer NOT NULL,
  package_type varchar(64) NOT NULL,
  gross_weight numeric(20, 4),
  net_weight numeric(20, 4),
  weight_unit varchar(16),
  length numeric(20, 4),
  width numeric(20, 4),
  height numeric(20, 4),
  dimension_unit varchar(16),
  notes varchar(500),
  CONSTRAINT supply_chain_warehouse_packing_packages_id_company_unique UNIQUE (id, company_id),
  CONSTRAINT supply_chain_warehouse_packing_packages_list_fkey
    FOREIGN KEY (packing_list_id, company_id)
    REFERENCES supply_chain_warehouse_packing_lists (id, company_id) ON DELETE RESTRICT,
  CONSTRAINT supply_chain_warehouse_packing_packages_unique UNIQUE (packing_list_id, package_number),
  CONSTRAINT supply_chain_warehouse_packing_packages_number_positive CHECK (package_number > 0),
  CONSTRAINT supply_chain_warehouse_packing_packages_type CHECK (char_length(btrim(package_type)) BETWEEN 1 AND 64),
  CONSTRAINT supply_chain_warehouse_packing_packages_weights CHECK (
    (gross_weight IS NULL OR gross_weight > 0)
    AND (net_weight IS NULL OR net_weight > 0)
    AND (gross_weight IS NULL OR net_weight IS NULL OR net_weight <= gross_weight)
    AND ((gross_weight IS NULL AND net_weight IS NULL) OR (weight_unit IS NOT NULL AND char_length(btrim(weight_unit)) BETWEEN 1 AND 16))
  ),
  CONSTRAINT supply_chain_warehouse_packing_packages_dimensions CHECK (
    (length IS NULL OR length > 0)
    AND (width IS NULL OR width > 0)
    AND (height IS NULL OR height > 0)
    AND ((length IS NULL AND width IS NULL AND height IS NULL) OR (dimension_unit IS NOT NULL AND char_length(btrim(dimension_unit)) BETWEEN 1 AND 16))
  )
);

CREATE INDEX supply_chain_warehouse_packing_packages_list_idx
  ON supply_chain_warehouse_packing_packages (packing_list_id, package_number);

CREATE TABLE supply_chain_warehouse_packing_package_lines (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  packing_list_id bigint NOT NULL,
  package_id bigint NOT NULL,
  picking_list_line_id bigint NOT NULL,
  picking_allocation_id bigint NOT NULL,
  line_number integer NOT NULL,
  item_ref varchar(100) NOT NULL,
  description varchar(500),
  unit varchar(32) NOT NULL,
  lot_code varchar(255),
  quantity numeric(20, 4) NOT NULL,
  CONSTRAINT supply_chain_warehouse_packing_pkg_lines_list_fkey
    FOREIGN KEY (packing_list_id, company_id)
    REFERENCES supply_chain_warehouse_packing_lists (id, company_id) ON DELETE RESTRICT,
  CONSTRAINT supply_chain_warehouse_packing_pkg_lines_pkg_fkey
    FOREIGN KEY (package_id, company_id)
    REFERENCES supply_chain_warehouse_packing_packages (id, company_id) ON DELETE RESTRICT,
  CONSTRAINT supply_chain_warehouse_packing_pkg_lines_pline_fkey
    FOREIGN KEY (picking_list_line_id, company_id)
    REFERENCES supply_chain_warehouse_picking_list_lines (id, company_id) ON DELETE RESTRICT,
  CONSTRAINT supply_chain_warehouse_packing_pkg_lines_alloc_fkey
    FOREIGN KEY (picking_allocation_id, company_id)
    REFERENCES supply_chain_warehouse_picking_allocations (id, company_id) ON DELETE RESTRICT,
  CONSTRAINT supply_chain_warehouse_packing_pkg_lines_unique UNIQUE (package_id, line_number),
  CONSTRAINT supply_chain_warehouse_packing_pkg_lines_line_positive CHECK (line_number > 0),
  CONSTRAINT supply_chain_warehouse_packing_pkg_lines_qty_positive CHECK (quantity > 0)
);

CREATE INDEX supply_chain_warehouse_packing_pkg_lines_list_idx
  ON supply_chain_warehouse_packing_package_lines (packing_list_id, package_id, line_number);

CREATE TABLE supply_chain_warehouse_packing_events (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  packing_list_id bigint NOT NULL,
  from_status varchar(24),
  to_status varchar(24) NOT NULL,
  actor_user_id bigint NOT NULL,
  actor_impersonator_id bigint,
  reason varchar(500),
  occurred_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT supply_chain_warehouse_packing_events_list_fkey
    FOREIGN KEY (packing_list_id, company_id)
    REFERENCES supply_chain_warehouse_packing_lists (id, company_id) ON DELETE RESTRICT
);

CREATE INDEX supply_chain_warehouse_packing_events_list_idx
  ON supply_chain_warehouse_packing_events (packing_list_id, id);

-- Functions and triggers for picking lists and packing lists.

CREATE FUNCTION supply_chain_warehouse_number_picking_list() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  IF NEW.status <> 'draft' THEN
    RAISE EXCEPTION 'a new picking list starts as a draft' USING ERRCODE = 'restrict_violation';
  END IF;
  NEW.picking_number := COALESCE(
    (SELECT max(picking_number) FROM supply_chain_warehouse_picking_lists
     WHERE company_id = NEW.company_id), 0) + 1;
  RETURN NEW;
END
$$;

CREATE FUNCTION supply_chain_warehouse_picking_list_rules() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  IF NEW.tenant_id <> OLD.tenant_id OR NEW.company_id <> OLD.company_id
    OR NEW.picking_number <> OLD.picking_number
    OR NEW.created_by_user_id <> OLD.created_by_user_id
    OR NEW.created_by_impersonator_id IS DISTINCT FROM OLD.created_by_impersonator_id
    OR NEW.created_at <> OLD.created_at THEN
    RAISE EXCEPTION 'a picking list keeps its company, number and creator'
      USING ERRCODE = 'restrict_violation';
  END IF;
  IF OLD.status <> 'draft' THEN
    IF NEW.warehouse_location_code <> OLD.warehouse_location_code
      OR NEW.sales_order_id IS DISTINCT FROM OLD.sales_order_id
      OR NEW.sales_order_number IS DISTINCT FROM OLD.sales_order_number
      OR NEW.reference IS DISTINCT FROM OLD.reference
      OR NEW.notes IS DISTINCT FROM OLD.notes THEN
      RAISE EXCEPTION 'a picking list cannot edit draft fields after leaving draft'
        USING ERRCODE = 'restrict_violation';
    END IF;
  END IF;
  IF NEW.status <> OLD.status THEN
    IF (OLD.status, NEW.status) NOT IN (
      ('draft', 'in_progress'),
      ('draft', 'picked'),
      ('draft', 'cancelled'),
      ('in_progress', 'picked'),
      ('in_progress', 'cancelled'),
      ('picked', 'packed'),
      ('picked', 'cancelled')
    ) THEN
      RAISE EXCEPTION 'a picking list does not go from % to %', OLD.status, NEW.status
        USING ERRCODE = 'restrict_violation';
    END IF;
  ELSIF OLD.status IN ('packed', 'cancelled') THEN
    RAISE EXCEPTION 'picking list % is %: it is fixed', OLD.id, OLD.status
      USING ERRCODE = 'restrict_violation';
  END IF;
  RETURN NEW;
END
$$;

CREATE FUNCTION supply_chain_warehouse_picking_line_rules() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
  list_status varchar(24);
  subject_id bigint;
BEGIN
  IF TG_OP = 'DELETE' THEN
    subject_id := OLD.picking_list_id;
  ELSE
    subject_id := NEW.picking_list_id;
  END IF;
  SELECT status INTO list_status FROM supply_chain_warehouse_picking_lists WHERE id = subject_id;
  IF TG_OP = 'DELETE' THEN
    IF list_status IS DISTINCT FROM 'draft' THEN
      RAISE EXCEPTION 'picking list % is %: lines cannot be deleted', subject_id, list_status
        USING ERRCODE = 'restrict_violation';
    END IF;
    RETURN OLD;
  END IF;
  IF TG_OP = 'INSERT' THEN
    IF list_status IS DISTINCT FROM 'draft' THEN
      RAISE EXCEPTION 'picking list % is %: lines cannot be added', subject_id, list_status
        USING ERRCODE = 'restrict_violation';
    END IF;
    IF NEW.picked_quantity <> 0 OR NEW.short_quantity <> 0 THEN
      RAISE EXCEPTION 'a new picking list line starts unpicked'
        USING ERRCODE = 'restrict_violation';
    END IF;
    RETURN NEW;
  END IF;
  IF TG_OP = 'UPDATE' THEN
    IF NEW.tenant_id <> OLD.tenant_id OR NEW.company_id <> OLD.company_id
      OR NEW.picking_list_id <> OLD.picking_list_id THEN
      RAISE EXCEPTION 'a picking list line keeps its picking list'
        USING ERRCODE = 'restrict_violation';
    END IF;
    IF list_status IS DISTINCT FROM 'draft' THEN
      IF NEW.line_number <> OLD.line_number
        OR NEW.item_ref <> OLD.item_ref
        OR NEW.description IS DISTINCT FROM OLD.description
        OR NEW.unit <> OLD.unit
        OR NEW.requested_quantity <> OLD.requested_quantity THEN
        RAISE EXCEPTION 'picking list % is %: requested line fields are fixed', subject_id, list_status
          USING ERRCODE = 'restrict_violation';
      END IF;
      IF NEW.picked_quantity < OLD.picked_quantity
        OR NEW.short_quantity < OLD.short_quantity THEN
        RAISE EXCEPTION 'picking list line quantities cannot decrease'
          USING ERRCODE = 'restrict_violation';
      END IF;
    END IF;
  END IF;
  RETURN NEW;
END
$$;

CREATE FUNCTION supply_chain_warehouse_picking_alloc_rules() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  IF NEW.tenant_id <> OLD.tenant_id OR NEW.company_id <> OLD.company_id
    OR NEW.picking_list_id <> OLD.picking_list_id
    OR NEW.picking_list_line_id <> OLD.picking_list_line_id
    OR NEW.pick_number <> OLD.pick_number
    OR NEW.line_number <> OLD.line_number
    OR NEW.item_ref <> OLD.item_ref
    OR NEW.unit <> OLD.unit
    OR NEW.lot_code IS DISTINCT FROM OLD.lot_code
    OR NEW.picked_quantity <> OLD.picked_quantity THEN
    RAISE EXCEPTION 'a picking allocation keeps its picked identity and quantity'
      USING ERRCODE = 'restrict_violation';
  END IF;
  RETURN NEW;
END
$$;

CREATE FUNCTION supply_chain_warehouse_picking_commit() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
  expected_from varchar(24);
BEGIN
  IF TG_OP = 'INSERT' THEN
    expected_from := NULL;
  ELSE
    expected_from := OLD.status;
  END IF;
  IF TG_OP = 'INSERT' OR NEW.status IS DISTINCT FROM OLD.status THEN
    IF NOT EXISTS (
      SELECT 1 FROM supply_chain_warehouse_picking_events
      WHERE picking_list_id = NEW.id
        AND from_status IS NOT DISTINCT FROM expected_from
        AND to_status = NEW.status
    ) THEN
      RAISE EXCEPTION 'picking list % transition to % requires a picking event row', NEW.id, NEW.status
        USING ERRCODE = 'restrict_violation';
    END IF;
  END IF;
  RETURN NULL;
END
$$;

CREATE FUNCTION supply_chain_warehouse_number_packing_list() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  IF NEW.status <> 'draft' THEN
    RAISE EXCEPTION 'a new packing list starts as a draft' USING ERRCODE = 'restrict_violation';
  END IF;
  NEW.packing_number := COALESCE(
    (SELECT max(packing_number) FROM supply_chain_warehouse_packing_lists
     WHERE company_id = NEW.company_id), 0) + 1;
  RETURN NEW;
END
$$;

CREATE FUNCTION supply_chain_warehouse_packing_list_rules() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  IF NEW.tenant_id <> OLD.tenant_id OR NEW.company_id <> OLD.company_id
    OR NEW.packing_number <> OLD.packing_number
    OR NEW.picking_list_id <> OLD.picking_list_id
    OR NEW.created_by_user_id <> OLD.created_by_user_id
    OR NEW.created_by_impersonator_id IS DISTINCT FROM OLD.created_by_impersonator_id
    OR NEW.created_at <> OLD.created_at THEN
    RAISE EXCEPTION 'a packing list keeps its company, number, picking list and creator'
      USING ERRCODE = 'restrict_violation';
  END IF;
  IF OLD.status <> 'draft' THEN
    IF NEW.ship_to IS DISTINCT FROM OLD.ship_to
      OR NEW.reference IS DISTINCT FROM OLD.reference
      OR NEW.notes IS DISTINCT FROM OLD.notes THEN
      RAISE EXCEPTION 'a packing list cannot edit draft fields after leaving draft'
        USING ERRCODE = 'restrict_violation';
    END IF;
  END IF;
  IF NEW.status <> OLD.status THEN
    IF (OLD.status, NEW.status) NOT IN (
      ('draft', 'packed'),
      ('draft', 'cancelled')
    ) THEN
      RAISE EXCEPTION 'a packing list does not go from % to %', OLD.status, NEW.status
        USING ERRCODE = 'restrict_violation';
    END IF;
  ELSIF OLD.status IN ('packed', 'cancelled') THEN
    RAISE EXCEPTION 'packing list % is %: it is fixed', OLD.id, OLD.status
      USING ERRCODE = 'restrict_violation';
  END IF;
  RETURN NEW;
END
$$;

CREATE FUNCTION supply_chain_warehouse_packing_child_rules() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
  list_status varchar(24);
  subject_id bigint;
BEGIN
  IF TG_OP = 'DELETE' THEN
    subject_id := OLD.packing_list_id;
  ELSE
    subject_id := NEW.packing_list_id;
  END IF;
  SELECT status INTO list_status FROM supply_chain_warehouse_packing_lists WHERE id = subject_id;
  IF list_status IS DISTINCT FROM 'draft' THEN
    RAISE EXCEPTION 'packing list % is %: packages are fixed', subject_id, list_status
      USING ERRCODE = 'restrict_violation';
  END IF;
  IF TG_OP = 'DELETE' THEN
    RETURN OLD;
  END IF;
  RETURN NEW;
END
$$;

CREATE FUNCTION supply_chain_warehouse_packing_commit() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
  expected_from varchar(24);
BEGIN
  IF TG_OP = 'INSERT' THEN
    expected_from := NULL;
  ELSE
    expected_from := OLD.status;
  END IF;
  IF TG_OP = 'INSERT' OR NEW.status IS DISTINCT FROM OLD.status THEN
    IF NOT EXISTS (
      SELECT 1 FROM supply_chain_warehouse_packing_events
      WHERE packing_list_id = NEW.id
        AND from_status IS NOT DISTINCT FROM expected_from
        AND to_status = NEW.status
    ) THEN
      RAISE EXCEPTION 'packing list % transition to % requires a packing event row', NEW.id, NEW.status
        USING ERRCODE = 'restrict_violation';
    END IF;
  END IF;
  RETURN NULL;
END
$$;

-- Attach triggers.
CREATE TRIGGER supply_chain_warehouse_picking_lists_number
  BEFORE INSERT ON supply_chain_warehouse_picking_lists
  FOR EACH ROW EXECUTE FUNCTION supply_chain_warehouse_number_picking_list();
CREATE TRIGGER supply_chain_warehouse_picking_lists_rules
  BEFORE UPDATE ON supply_chain_warehouse_picking_lists
  FOR EACH ROW EXECUTE FUNCTION supply_chain_warehouse_picking_list_rules();
CREATE TRIGGER supply_chain_warehouse_picking_lists_keep
  BEFORE DELETE ON supply_chain_warehouse_picking_lists
  FOR EACH ROW EXECUTE FUNCTION supply_chain_warehouse_refuse_change();
CREATE TRIGGER supply_chain_warehouse_picking_lists_no_truncate
  BEFORE TRUNCATE ON supply_chain_warehouse_picking_lists
  FOR EACH STATEMENT EXECUTE FUNCTION supply_chain_warehouse_refuse_change();
CREATE CONSTRAINT TRIGGER supply_chain_warehouse_picking_lists_commit
  AFTER INSERT OR UPDATE ON supply_chain_warehouse_picking_lists
  DEFERRABLE INITIALLY DEFERRED
  FOR EACH ROW EXECUTE FUNCTION supply_chain_warehouse_picking_commit();

CREATE TRIGGER supply_chain_warehouse_picking_lines_rules
  BEFORE INSERT OR UPDATE OR DELETE ON supply_chain_warehouse_picking_list_lines
  FOR EACH ROW EXECUTE FUNCTION supply_chain_warehouse_picking_line_rules();
CREATE TRIGGER supply_chain_warehouse_picking_lines_no_truncate
  BEFORE TRUNCATE ON supply_chain_warehouse_picking_list_lines
  FOR EACH STATEMENT EXECUTE FUNCTION supply_chain_warehouse_refuse_change();

CREATE TRIGGER supply_chain_warehouse_picking_allocs_rules
  BEFORE UPDATE ON supply_chain_warehouse_picking_allocations
  FOR EACH ROW EXECUTE FUNCTION supply_chain_warehouse_picking_alloc_rules();
CREATE TRIGGER supply_chain_warehouse_picking_allocs_keep
  BEFORE DELETE ON supply_chain_warehouse_picking_allocations
  FOR EACH ROW EXECUTE FUNCTION supply_chain_warehouse_refuse_change();
CREATE TRIGGER supply_chain_warehouse_picking_allocs_no_truncate
  BEFORE TRUNCATE ON supply_chain_warehouse_picking_allocations
  FOR EACH STATEMENT EXECUTE FUNCTION supply_chain_warehouse_refuse_change();

CREATE TRIGGER supply_chain_warehouse_picking_events_stamp
  BEFORE INSERT ON supply_chain_warehouse_picking_events
  FOR EACH ROW EXECUTE FUNCTION supply_chain_warehouse_stamp();
CREATE TRIGGER supply_chain_warehouse_picking_events_keep
  BEFORE UPDATE OR DELETE ON supply_chain_warehouse_picking_events
  FOR EACH ROW EXECUTE FUNCTION supply_chain_warehouse_refuse_change();
CREATE TRIGGER supply_chain_warehouse_picking_events_no_truncate
  BEFORE TRUNCATE ON supply_chain_warehouse_picking_events
  FOR EACH STATEMENT EXECUTE FUNCTION supply_chain_warehouse_refuse_change();

CREATE TRIGGER supply_chain_warehouse_packing_lists_number
  BEFORE INSERT ON supply_chain_warehouse_packing_lists
  FOR EACH ROW EXECUTE FUNCTION supply_chain_warehouse_number_packing_list();
CREATE TRIGGER supply_chain_warehouse_packing_lists_rules
  BEFORE UPDATE ON supply_chain_warehouse_packing_lists
  FOR EACH ROW EXECUTE FUNCTION supply_chain_warehouse_packing_list_rules();
CREATE TRIGGER supply_chain_warehouse_packing_lists_keep
  BEFORE DELETE ON supply_chain_warehouse_packing_lists
  FOR EACH ROW EXECUTE FUNCTION supply_chain_warehouse_refuse_change();
CREATE TRIGGER supply_chain_warehouse_packing_lists_no_truncate
  BEFORE TRUNCATE ON supply_chain_warehouse_packing_lists
  FOR EACH STATEMENT EXECUTE FUNCTION supply_chain_warehouse_refuse_change();
CREATE CONSTRAINT TRIGGER supply_chain_warehouse_packing_lists_commit
  AFTER INSERT OR UPDATE ON supply_chain_warehouse_packing_lists
  DEFERRABLE INITIALLY DEFERRED
  FOR EACH ROW EXECUTE FUNCTION supply_chain_warehouse_packing_commit();

CREATE TRIGGER supply_chain_warehouse_packing_packages_rules
  BEFORE INSERT OR UPDATE OR DELETE ON supply_chain_warehouse_packing_packages
  FOR EACH ROW EXECUTE FUNCTION supply_chain_warehouse_packing_child_rules();
CREATE TRIGGER supply_chain_warehouse_packing_packages_no_truncate
  BEFORE TRUNCATE ON supply_chain_warehouse_packing_packages
  FOR EACH STATEMENT EXECUTE FUNCTION supply_chain_warehouse_refuse_change();

CREATE TRIGGER supply_chain_warehouse_packing_pkg_lines_rules
  BEFORE INSERT OR UPDATE OR DELETE ON supply_chain_warehouse_packing_package_lines
  FOR EACH ROW EXECUTE FUNCTION supply_chain_warehouse_packing_child_rules();
CREATE TRIGGER supply_chain_warehouse_packing_pkg_lines_no_truncate
  BEFORE TRUNCATE ON supply_chain_warehouse_packing_package_lines
  FOR EACH STATEMENT EXECUTE FUNCTION supply_chain_warehouse_refuse_change();

CREATE TRIGGER supply_chain_warehouse_packing_events_stamp
  BEFORE INSERT ON supply_chain_warehouse_packing_events
  FOR EACH ROW EXECUTE FUNCTION supply_chain_warehouse_stamp();
CREATE TRIGGER supply_chain_warehouse_packing_events_keep
  BEFORE UPDATE OR DELETE ON supply_chain_warehouse_packing_events
  FOR EACH ROW EXECUTE FUNCTION supply_chain_warehouse_refuse_change();
CREATE TRIGGER supply_chain_warehouse_packing_events_no_truncate
  BEFORE TRUNCATE ON supply_chain_warehouse_packing_events
  FOR EACH STATEMENT EXECUTE FUNCTION supply_chain_warehouse_refuse_change();
