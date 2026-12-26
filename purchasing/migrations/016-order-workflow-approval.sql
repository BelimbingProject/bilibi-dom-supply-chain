-- Purchasing 016: optional purchase-order approval on base/workflow.
-- Preserve independent review for every company that already submitted,
-- approved or amended a non-opening order, including one later returned to
-- draft or cancelled before approval. Fresh companies and companies with
-- only drafts or imported opening orders start without a rule.
-- A submitted order that is not yet linked to a round stays where it is.
-- There are no real pre-release users, and a buyer routes any draft or
-- submitted test row by submitting it. The migration does not open a round.

SELECT base_workflow_install_approval_policy(
  tenant_id,
  company_id,
  'supply_chain.purchase_order',
  'supply-chain.purchasing.orders.approve',
  'Preserve purchase order approval on upgrade',
  false
)
FROM (
  SELECT DISTINCT o.tenant_id, o.company_id
  FROM supply_chain_purchasing_orders o
  WHERE NOT o.opening
    AND o.company_id > 0
    AND (
      o.status = 'submitted'
      OR o.submitted_by_user_id IS NOT NULL
      OR o.approved_by_user_id IS NOT NULL
      OR o.amendment_count > 0
      OR EXISTS (
        SELECT 1 FROM supply_chain_purchasing_order_events e
        WHERE e.order_id = o.id AND e.to_status IN ('submitted', 'approved')
      )
    )
) AS prior;

ALTER TABLE supply_chain_purchasing_orders
  ADD COLUMN version bigint NOT NULL DEFAULT 1,
  ADD COLUMN approval_request_id bigint,
  ADD COLUMN approval_pending boolean NOT NULL DEFAULT false,
  ADD CONSTRAINT supply_chain_purchasing_orders_version
    CHECK (version > 0),
  ADD CONSTRAINT supply_chain_purchasing_orders_approval_pending
    CHECK (NOT approval_pending OR (status = 'submitted' AND approval_request_id IS NOT NULL)),
  DROP CONSTRAINT supply_chain_purchasing_orders_lifecycle,
  ADD CONSTRAINT supply_chain_purchasing_orders_lifecycle CHECK (
    ((approved_by_user_id IS NULL) = (approved_at IS NULL))
    AND (
      (status = 'draft' AND submitted_by_user_id IS NULL AND submitted_at IS NULL
        AND approved_by_user_id IS NULL AND approved_at IS NULL AND sent_at IS NULL
        AND closed_at IS NULL AND cancelled_at IS NULL AND amendment_count = 0)
      OR (status = 'submitted' AND submitted_by_user_id IS NOT NULL AND submitted_at IS NOT NULL
        AND approved_by_user_id IS NULL AND approved_at IS NULL AND sent_at IS NULL
        AND closed_at IS NULL AND cancelled_at IS NULL)
      OR (status = 'approved' AND submitted_by_user_id IS NOT NULL AND submitted_at IS NOT NULL
        AND sent_at IS NULL AND closed_at IS NULL AND cancelled_at IS NULL)
      OR (status IN ('sent', 'partially_received') AND submitted_by_user_id IS NOT NULL
        AND submitted_at IS NOT NULL AND sent_at IS NOT NULL
        AND closed_at IS NULL AND cancelled_at IS NULL)
      OR (status = 'closed' AND submitted_by_user_id IS NOT NULL AND submitted_at IS NOT NULL
        AND sent_at IS NOT NULL AND closed_at IS NOT NULL AND cancelled_at IS NULL)
      OR (status = 'cancelled' AND cancelled_at IS NOT NULL AND closed_at IS NULL)
    )
  );

CREATE INDEX supply_chain_purchasing_orders_approval_request_index
  ON supply_chain_purchasing_orders (tenant_id, approval_request_id)
  WHERE approval_request_id IS NOT NULL;

CREATE OR REPLACE FUNCTION supply_chain_purchasing_number_amendment() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
  current_order supply_chain_purchasing_orders%ROWTYPE;
BEGIN
  SELECT * INTO current_order FROM supply_chain_purchasing_orders WHERE id = NEW.order_id;

  IF current_order.id IS NULL OR (
    current_order.status NOT IN ('approved', 'sent')
    AND NOT (
      current_order.status = 'submitted'
      AND current_order.amendment_count > 0
      AND NOT current_order.approval_pending
    )
  ) THEN
    RAISE EXCEPTION 'purchase order % is %: only an approved, sent or returned amended order is amended',
      NEW.order_id, current_order.status
      USING ERRCODE = 'restrict_violation';
  END IF;

  NEW.amendment_number := COALESCE(
    (SELECT max(amendment_number) FROM supply_chain_purchasing_order_amendments
     WHERE order_id = NEW.order_id), 0) + 1;
  NEW.occurred_at := clock_timestamp() AT TIME ZONE 'UTC';
  RETURN NEW;
END
$$;

CREATE OR REPLACE FUNCTION supply_chain_purchasing_order_header_rules() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  IF NEW.tenant_id <> OLD.tenant_id OR NEW.company_id <> OLD.company_id
    OR NEW.order_number <> OLD.order_number
    OR NEW.created_by_user_id <> OLD.created_by_user_id
    OR NEW.created_by_impersonator_id IS DISTINCT FROM OLD.created_by_impersonator_id THEN
    RAISE EXCEPTION 'a purchase order keeps its company, number and creator'
      USING ERRCODE = 'restrict_violation';
  END IF;

  IF OLD.status = 'draft' THEN
    IF NEW.status IN ('draft', 'submitted', 'approved', 'cancelled') THEN
      RETURN NEW;
    END IF;

    RAISE EXCEPTION 'a purchase order does not go from % to %', OLD.status, NEW.status
      USING ERRCODE = 'restrict_violation';
  END IF;

  IF NEW.supplier_id <> OLD.supplier_id OR NEW.currency_code <> OLD.currency_code
    OR NEW.purchase_request_id IS DISTINCT FROM OLD.purchase_request_id THEN
    RAISE EXCEPTION 'purchase order % is %: its supplier, currency and request are fixed',
      OLD.id, OLD.status
      USING ERRCODE = 'restrict_violation';
  END IF;

  IF NEW.status <> OLD.status THEN
    IF (OLD.status, NEW.status) NOT IN (('submitted', 'approved'), ('submitted', 'draft'),
      ('submitted', 'cancelled'), ('approved', 'sent'), ('approved', 'submitted'),
      ('approved', 'cancelled'), ('sent', 'partially_received'), ('sent', 'closed'),
      ('sent', 'submitted'), ('sent', 'approved'), ('sent', 'cancelled'),
      ('partially_received', 'closed'), ('partially_received', 'cancelled'),
      ('closed', 'partially_received')) THEN
      RAISE EXCEPTION 'a purchase order does not go from % to %', OLD.status, NEW.status
        USING ERRCODE = 'restrict_violation';
    END IF;

    IF NEW.amendment_count <> OLD.amendment_count THEN
      RAISE EXCEPTION 'a purchase order is not amended in the same change as a transition'
        USING ERRCODE = 'restrict_violation';
    END IF;
  ELSIF NEW.amendment_count = OLD.amendment_count + 1 THEN
    IF OLD.status NOT IN ('approved', 'sent')
      AND NOT (OLD.status = 'submitted' AND OLD.amendment_count > 0 AND NOT OLD.approval_pending) THEN
      RAISE EXCEPTION 'purchase order % is %: only an approved, sent or returned amended order is amended',
        OLD.id, OLD.status
        USING ERRCODE = 'restrict_violation';
    END IF;

    RETURN NEW;
  ELSIF OLD.status = 'submitted' AND NEW.amendment_count = OLD.amendment_count THEN
    NULL;
  ELSIF OLD.status = 'approved'
    AND NEW.amendment_count = OLD.amendment_count
    AND NEW.version = OLD.version + 1
    AND NEW.approved_by_user_id IS NULL THEN
    NULL;
  ELSE
    RAISE EXCEPTION 'purchase order % is %: it changes only by a transition or an amendment',
      OLD.id, OLD.status
      USING ERRCODE = 'restrict_violation';
  END IF;

  IF NEW.reference IS DISTINCT FROM OLD.reference OR NEW.notes IS DISTINCT FROM OLD.notes
    OR NEW.expected_on IS DISTINCT FROM OLD.expected_on
    OR NEW.custom_fields IS DISTINCT FROM OLD.custom_fields THEN
    RAISE EXCEPTION 'purchase order % is %: its reference, notes and date change only by an amendment',
      OLD.id, OLD.status
      USING ERRCODE = 'restrict_violation';
  END IF;

  RETURN NEW;
END
$$;

CREATE OR REPLACE FUNCTION supply_chain_purchasing_order_line_rules() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
  current_order supply_chain_purchasing_orders%ROWTYPE;
  subject_id bigint;
  expected supply_chain_purchasing_order_lines%ROWTYPE;
BEGIN
  IF TG_OP = 'DELETE' THEN
    subject_id := OLD.order_id;
  ELSE
    subject_id := NEW.order_id;
  END IF;

  SELECT * INTO current_order FROM supply_chain_purchasing_orders WHERE id = subject_id;

  IF TG_OP = 'DELETE' THEN
    IF current_order.status IS DISTINCT FROM 'draft' THEN
      RAISE EXCEPTION 'purchase order % is %: its lines are kept', subject_id, current_order.status
        USING ERRCODE = 'restrict_violation';
    END IF;

    RETURN OLD;
  END IF;

  IF TG_OP = 'INSERT' THEN
    IF NEW.superseded_by_amendment_id IS NOT NULL OR NEW.received_quantity <> 0 THEN
      RAISE EXCEPTION 'a new purchase order line is current and unreceived'
        USING ERRCODE = 'restrict_violation';
    END IF;

    IF current_order.status = 'draft' AND NEW.amendment_id IS NULL THEN
      RETURN NEW;
    END IF;

    IF (
      current_order.status IN ('approved', 'sent')
      OR (
        current_order.status = 'submitted'
        AND current_order.amendment_count > 0
        AND NOT current_order.approval_pending
      )
    ) AND NEW.amendment_id IS NOT NULL THEN
      RETURN NEW;
    END IF;

    RAISE EXCEPTION 'purchase order % is %: a line is added to a draft, or by an amendment',
      subject_id, current_order.status
      USING ERRCODE = 'restrict_violation';
  END IF;

  IF NEW.tenant_id <> OLD.tenant_id OR NEW.company_id <> OLD.company_id
    OR NEW.order_id <> OLD.order_id THEN
    RAISE EXCEPTION 'a purchase order line keeps its order'
      USING ERRCODE = 'restrict_violation';
  END IF;

  IF current_order.status = 'draft' THEN
    IF NEW.amendment_id IS NOT NULL OR NEW.superseded_by_amendment_id IS NOT NULL
      OR NEW.received_quantity <> 0 THEN
      RAISE EXCEPTION 'a draft purchase order line is current and unreceived'
        USING ERRCODE = 'restrict_violation';
    END IF;

    RETURN NEW;
  END IF;

  expected := OLD;
  expected.received_quantity := NEW.received_quantity;

  IF NEW IS NOT DISTINCT FROM expected THEN
    IF current_order.status IN ('sent', 'partially_received') AND OLD.superseded_by_amendment_id IS NULL THEN
      RETURN NEW;
    END IF;

    RAISE EXCEPTION 'purchase order % is %: a receipt is recorded against a sent order',
      subject_id, current_order.status
      USING ERRCODE = 'restrict_violation';
  END IF;

  expected := OLD;
  expected.superseded_by_amendment_id := NEW.superseded_by_amendment_id;

  IF NEW IS NOT DISTINCT FROM expected AND OLD.superseded_by_amendment_id IS NULL
    AND NEW.superseded_by_amendment_id IS NOT NULL THEN
    IF current_order.status IN ('approved', 'sent')
      OR (
        current_order.status = 'submitted'
        AND current_order.amendment_count > 0
        AND NOT current_order.approval_pending
      ) THEN
      RETURN NEW;
    END IF;

    RAISE EXCEPTION 'purchase order % is %: only an approved, sent or returned amended order is amended',
      subject_id, current_order.status
      USING ERRCODE = 'restrict_violation';
  END IF;

  RAISE EXCEPTION 'purchase order % is %: its lines change only by an amendment or a receipt',
    subject_id, current_order.status
    USING ERRCODE = 'restrict_violation';
END
$$;

CREATE OR REPLACE FUNCTION supply_chain_purchasing_order_audited() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
  previous varchar(20);
BEGIN
  IF TG_OP = 'UPDATE' AND NEW.amendment_count <> OLD.amendment_count THEN
    IF NOT EXISTS (
      SELECT 1 FROM supply_chain_purchasing_order_amendments
      WHERE order_id = NEW.id AND amendment_number = NEW.amendment_count
        AND occurred_at >= now() AT TIME ZONE 'UTC'
    ) THEN
      RAISE EXCEPTION 'purchase order % counts amendment % without its record',
        NEW.id, NEW.amendment_count
        USING ERRCODE = 'check_violation';
    END IF;
  END IF;

  IF TG_OP = 'UPDATE' THEN
    previous := OLD.status;

    IF previous IN ('approved', 'sent')
      AND NEW.status IN ('submitted', 'approved')
      AND (NEW.status <> previous OR NEW.version <> OLD.version) THEN
      IF NOT EXISTS (
        SELECT 1 FROM supply_chain_purchasing_order_amendments
        WHERE order_id = NEW.id AND amendment_number = NEW.amendment_count
          AND occurred_at >= now() AT TIME ZONE 'UTC'
      ) THEN
        RAISE EXCEPTION 'purchase order % changed lines without an amendment', NEW.id
          USING ERRCODE = 'check_violation';
      END IF;
    END IF;

    IF NEW.status = previous
      AND NOT (previous = 'approved' AND NEW.version <> OLD.version)
      AND NOT (previous = 'submitted' AND OLD.approval_pending AND NOT NEW.approval_pending) THEN
      RETURN NULL;
    END IF;
  END IF;

  IF NOT EXISTS (
    SELECT 1 FROM supply_chain_purchasing_order_events
    WHERE order_id = NEW.id AND from_status IS NOT DISTINCT FROM previous
      AND to_status = NEW.status AND occurred_at >= now() AT TIME ZONE 'UTC'
  ) THEN
    RAISE EXCEPTION 'purchase order % became % without a history row', NEW.id, NEW.status
      USING ERRCODE = 'check_violation';
  END IF;

  RETURN NULL;
END
$$;
