-- Purchasing 025: goods received against a delivery notice.
--
-- Receiving names the notice a receipt answers. Each notice line then keeps
-- the quantity received against it, and a notice whose lines have all arrived
-- becomes `received`. Reversing such a receipt takes the quantity back and
-- reopens the notice. Existing notices keep their status and start with
-- nothing received against them.

ALTER TABLE supply_chain_purchasing_delivery_notice_lines
  ADD COLUMN received_quantity numeric(20, 4) NOT NULL DEFAULT 0,
  ADD CONSTRAINT supply_chain_purchasing_delivery_notice_lines_received
    CHECK (received_quantity >= 0);

ALTER TABLE supply_chain_purchasing_delivery_notices
  DROP CONSTRAINT supply_chain_purchasing_delivery_notices_status_check,
  ADD CONSTRAINT supply_chain_purchasing_delivery_notices_status_check
    CHECK (status IN ('draft', 'submitted', 'accepted', 'rejected', 'cancelled', 'received')),
  -- Goods may arrive before staff decide the notice, so a received notice is
  -- decided or not.
  DROP CONSTRAINT supply_chain_purchasing_delivery_notices_decided,
  ADD CONSTRAINT supply_chain_purchasing_delivery_notices_decided
    CHECK (CASE WHEN status IN ('accepted', 'rejected') THEN decided_at IS NOT NULL
                WHEN status = 'received' THEN true
                ELSE decided_at IS NULL END);

-- A submitted notice still keeps its lines: only the quantity received
-- against a line moves, and only while the notice is one goods arrive on.
CREATE OR REPLACE FUNCTION supply_chain_purchasing_notice_lines_guard() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE notice_status text;
BEGIN
  SELECT status INTO notice_status
    FROM supply_chain_purchasing_delivery_notices
   WHERE id = COALESCE(NEW.notice_id, OLD.notice_id);
  IF notice_status = 'draft' THEN
    RETURN COALESCE(NEW, OLD);
  END IF;
  IF TG_OP = 'UPDATE'
     AND notice_status IN ('submitted', 'accepted', 'received')
     AND (NEW.id, NEW.tenant_id, NEW.company_id, NEW.notice_id, NEW.order_line_id, NEW.quantity)
         IS NOT DISTINCT FROM
         (OLD.id, OLD.tenant_id, OLD.company_id, OLD.notice_id, OLD.order_line_id, OLD.quantity)
  THEN
    RETURN NEW;
  END IF;
  RAISE EXCEPTION 'a delivery notice keeps its lines once submitted'
    USING ERRCODE = 'restrict_violation';
END
$$;

-- A rejected or cancelled notice keeps its status. An accepted one may only
-- become received, and a received one may only reopen to what it was.
CREATE OR REPLACE FUNCTION supply_chain_purchasing_notice_status_guard() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  IF NEW.status = OLD.status THEN
    RETURN NEW;
  END IF;
  IF OLD.status IN ('rejected', 'cancelled')
     OR (OLD.status = 'accepted' AND NEW.status <> 'received')
     OR (OLD.status = 'received' AND NEW.status NOT IN ('submitted', 'accepted'))
     OR (NEW.status = 'received' AND OLD.status NOT IN ('submitted', 'accepted'))
  THEN
    RAISE EXCEPTION 'a decided delivery notice keeps its status'
      USING ERRCODE = 'restrict_violation';
  END IF;
  RETURN NEW;
END
$$;
