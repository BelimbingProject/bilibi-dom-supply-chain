-- Mail stays in Base. Keep the approved fingerprint and dispatch evidence,
-- never another copy of the supplier address or the order.
CREATE TABLE supply_chain_purchasing_order_emails (
    tenant_id bigint NOT NULL,
    company_id bigint NOT NULL,
    order_id bigint NOT NULL,
    amendment_count integer NOT NULL,
    job_id bigint PRIMARY KEY,
    fingerprint text NOT NULL,
    attempted boolean NOT NULL DEFAULT false
);
CREATE INDEX supply_chain_purchasing_order_emails_latest
    ON supply_chain_purchasing_order_emails (tenant_id, company_id, order_id, amendment_count, job_id DESC);
