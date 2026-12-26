-- Purchasing 017: optional purchase-request approval on base/workflow.
-- With no published purchase-request approval rule, confirming a draft
-- completes directly to `approved` (`submitted_by_user_id` records who
-- confirmed it while `decided_by_user_id` remains null). A request already
-- `submitted` with no workflow round uses that same confirmation and keeps
-- its submitter; this migration does not rewrite those rows. With a published
-- rule, `submit` opens a Workflow round and final approval or rejection stamps
-- `decided_by_user_id`.

ALTER TABLE supply_chain_purchasing_requests
  DROP CONSTRAINT supply_chain_purchasing_requests_lifecycle,
  ADD CONSTRAINT supply_chain_purchasing_requests_lifecycle CHECK (
    ((decided_by_user_id IS NULL) = (decided_at IS NULL))
    AND (
      (status = 'draft' AND submitted_by_user_id IS NULL AND submitted_at IS NULL
        AND decided_by_user_id IS NULL AND decided_at IS NULL AND decision_reason IS NULL)
      OR (status = 'submitted' AND submitted_by_user_id IS NOT NULL AND submitted_at IS NOT NULL
        AND decided_by_user_id IS NULL AND decided_at IS NULL AND decision_reason IS NULL)
      OR (status = 'approved' AND submitted_by_user_id IS NOT NULL AND submitted_at IS NOT NULL
        AND (decided_by_user_id IS NOT NULL OR decision_reason IS NULL))
      OR (status = 'rejected' AND submitted_by_user_id IS NOT NULL AND submitted_at IS NOT NULL
        AND decided_by_user_id IS NOT NULL AND decided_at IS NOT NULL AND decision_reason IS NOT NULL)
      OR status = 'cancelled'
    )
  );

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
    IF (OLD.status, NEW.status) NOT IN (
      ('draft', 'submitted'),
      ('draft', 'approved'),
      ('draft', 'cancelled'),
      ('submitted', 'draft'),
      ('submitted', 'approved'),
      ('submitted', 'rejected'),
      ('submitted', 'cancelled'),
      ('approved', 'cancelled')
    ) THEN
      RAISE EXCEPTION 'a purchase request does not go from % to %', OLD.status, NEW.status
        USING ERRCODE = 'restrict_violation';
    END IF;
  ELSIF OLD.status = 'submitted'
    AND OLD.approval_request_id IS NULL
    AND (
      NEW.approval_request_id IS NOT NULL
      OR (OLD.currency_code IS NULL AND NEW.currency_code IS NOT NULL)
    ) THEN
    -- Linking a submitted request to its Workflow approval round, or filling
    -- a missing currency before that link, does not alter its other fields.
    NULL;
  ELSIF OLD.status <> 'draft' THEN
    RAISE EXCEPTION 'purchase request % is %: it changes only by a status transition',
      OLD.id, OLD.status
      USING ERRCODE = 'restrict_violation';
  END IF;

  IF OLD.status <> 'draft' AND (NEW.title <> OLD.title
    OR NEW.justification IS DISTINCT FROM OLD.justification
    OR NEW.needed_on IS DISTINCT FROM OLD.needed_on
    OR (
      NEW.currency_code IS DISTINCT FROM OLD.currency_code
      AND NOT (
        OLD.status = 'submitted'
        AND OLD.approval_request_id IS NULL
        AND OLD.currency_code IS NULL
        AND NEW.currency_code IS NOT NULL
      )
    )
    OR NEW.category IS DISTINCT FROM OLD.category) THEN
    RAISE EXCEPTION 'purchase request % is %: its title, justification, date, currency and category are fixed',
      OLD.id, OLD.status
      USING ERRCODE = 'restrict_violation';
  END IF;

  RETURN NEW;
END
$$;
