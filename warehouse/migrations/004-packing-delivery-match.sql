-- Explicit delivery draft matching on packing lists to prefill shipping
-- details and prevent duplicate delivery orders when packing completes.

ALTER TABLE supply_chain_warehouse_packing_lists
  ADD COLUMN matched_delivery_id bigint,
  ADD COLUMN matched_delivery_number varchar(64),
  ADD CONSTRAINT supply_chain_warehouse_packing_lists_matched_delivery CHECK (
    (matched_delivery_id IS NULL AND matched_delivery_number IS NULL)
    OR (
      matched_delivery_id IS NOT NULL
      AND matched_delivery_id > 0
      AND sales_order_id IS NOT NULL
      AND (
        matched_delivery_number IS NULL
        OR char_length(btrim(matched_delivery_number)) BETWEEN 1 AND 64
      )
    )
  );

CREATE UNIQUE INDEX supply_chain_warehouse_packing_lists_matched_delivery_unique
  ON supply_chain_warehouse_packing_lists (tenant_id, company_id, matched_delivery_id)
  WHERE matched_delivery_id IS NOT NULL AND status <> 'cancelled';

CREATE OR REPLACE FUNCTION supply_chain_warehouse_packing_list_rules() RETURNS trigger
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
      OR NEW.notes IS DISTINCT FROM OLD.notes
      OR NEW.matched_delivery_id IS DISTINCT FROM OLD.matched_delivery_id
      OR NEW.matched_delivery_number IS DISTINCT FROM OLD.matched_delivery_number THEN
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
