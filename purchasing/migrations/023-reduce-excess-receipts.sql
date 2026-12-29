-- Keep the line guards from 016. A return or reversal can reduce a
-- closed order's excess without reopening it or changing any other field.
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
    IF OLD.superseded_by_amendment_id IS NULL AND (
      current_order.status IN ('sent', 'partially_received')
      OR (current_order.status = 'closed'
          AND NEW.received_quantity < OLD.received_quantity
          AND NEW.received_quantity >= OLD.quantity)
    ) THEN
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
