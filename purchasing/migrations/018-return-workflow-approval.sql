-- Purchasing 018: optional purchase-return approval on base/workflow.
-- With no published purchase-return approval rule, completing a draft (or an
-- unlinked submitted return) posts it in one step and records the actor on the
-- return and its event. With a published rule, submission opens a Workflow
-- round (`supply_chain.purchase_return`) and final approval posts the return in
-- the same transaction.

ALTER TABLE supply_chain_purchasing_returns
  ADD COLUMN version bigint NOT NULL DEFAULT 1,
  ADD COLUMN approval_request_id bigint,
  ADD COLUMN approval_pending boolean NOT NULL DEFAULT false,
  ADD CONSTRAINT supply_chain_purchasing_returns_version
    CHECK (version > 0),
  ADD CONSTRAINT supply_chain_purchasing_returns_approval_pending
    CHECK (NOT approval_pending OR (status = 'submitted' AND approval_request_id IS NOT NULL));

CREATE INDEX supply_chain_purchasing_returns_approval_request_index
  ON supply_chain_purchasing_returns (tenant_id, approval_request_id)
  WHERE approval_request_id IS NOT NULL;

CREATE OR REPLACE FUNCTION supply_chain_purchasing_return_header_rules() RETURNS trigger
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
    IF NEW.status = OLD.status OR NEW.status IN ('submitted', 'posted', 'cancelled') THEN
      RETURN NEW;
    END IF;
    RAISE EXCEPTION 'a purchase return does not go from draft to %', NEW.status
      USING ERRCODE = 'restrict_violation';
  END IF;
  IF NEW.reason IS DISTINCT FROM OLD.reason THEN
    RAISE EXCEPTION 'purchase return % is %: its reason is fixed', OLD.id, OLD.status
      USING ERRCODE = 'restrict_violation';
  END IF;
  IF OLD.status = 'submitted' THEN
    IF NEW.status IN ('draft', 'posted', 'cancelled') THEN
      RETURN NEW;
    END IF;
    IF NEW.status = 'submitted'
      AND NOT OLD.approval_pending
      AND NEW.approval_pending
      AND NEW.approval_request_id IS NOT NULL THEN
      RETURN NEW;
    END IF;
  END IF;
  RAISE EXCEPTION 'purchase return % is %: that action no longer applies', OLD.id, OLD.status
    USING ERRCODE = 'restrict_violation';
END $$;
