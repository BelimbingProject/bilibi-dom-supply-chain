ALTER TABLE supply_chain_purchasing_delivery_notices
  ADD COLUMN documents jsonb NOT NULL DEFAULT '{}'::jsonb
  CHECK (jsonb_typeof(documents) = 'object');

-- Adopt the existing Media originals as private attachments. Keep the asset
-- IDs and storage keys so the migration never copies or removes file bytes.
WITH adopted AS (
  UPDATE base_media_assets a SET private = true
  FROM supply_chain_purchasing_delivery_notices n
  WHERE a.tenant_id = n.tenant_id AND a.id = n.delivery_note_asset_id
  RETURNING a.id, a.tenant_id, n.id AS notice_id, a.created_at,
            coalesce(a.created_by_id, n.created_by_user_id) AS uploader,
            n.status, n.submitted_at, n.updated_at
), attachments AS (
  INSERT INTO base_media_attachments
    (public_id, tenant_id, media_asset_id, subject_type, subject_id, state,
     uploaded_by_type, uploaded_by_id, submitted_at, retained_at, created_at)
  SELECT '0000000000' || lpad(upper(to_hex(id)),16,'0'), tenant_id, id,
         'supply_chain.delivery_notice', notice_id::text,
         CASE WHEN status = 'draft' THEN 'draft' ELSE 'submitted' END,
         'user', uploader,
         CASE WHEN status <> 'draft' THEN coalesce(submitted_at, updated_at) AT TIME ZONE 'UTC' END,
         CASE WHEN status = 'draft' THEN now() END,
         created_at
  FROM adopted
  RETURNING tenant_id, subject_id, public_id
)
UPDATE supply_chain_purchasing_delivery_notices n
SET documents = jsonb_build_object('delivery_note', a.public_id)
FROM attachments a
WHERE n.tenant_id = a.tenant_id AND n.id = a.subject_id::bigint;

ALTER TABLE supply_chain_purchasing_delivery_notices DROP COLUMN delivery_note_asset_id;
