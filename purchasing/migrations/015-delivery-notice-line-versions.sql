CREATE FUNCTION supply_chain_purchasing_notice_line_versions(bigint, bigint, bigint)
RETURNS TABLE (line_id bigint, current_line_id bigint)
LANGUAGE sql STABLE AS $$
  WITH RECURSIVE versions AS (
    SELECT id AS line_id, id AS current_line_id, line_number, amendment_id,
           unit, external_item_ref, description
    FROM supply_chain_purchasing_order_lines
    WHERE tenant_id = $1 AND company_id = $2 AND order_id = $3
      AND superseded_by_amendment_id IS NULL
    UNION ALL
    SELECT previous.id, versions.current_line_id, previous.line_number, previous.amendment_id,
           previous.unit, previous.external_item_ref, previous.description
    FROM versions
    JOIN supply_chain_purchasing_order_lines previous
      ON previous.tenant_id = $1 AND previous.company_id = $2 AND previous.order_id = $3
     AND previous.superseded_by_amendment_id = versions.amendment_id
     AND previous.line_number = versions.line_number AND previous.unit = versions.unit
     AND previous.external_item_ref IS NOT DISTINCT FROM versions.external_item_ref
     AND (previous.external_item_ref IS NOT NULL OR previous.description = versions.description)
  )
  SELECT line_id, current_line_id FROM versions;
$$;
