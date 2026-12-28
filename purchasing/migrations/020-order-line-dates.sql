-- No inferred dates. A line with neither date uses the order's current default.
ALTER TABLE supply_chain_purchasing_order_lines
    ADD COLUMN requested_on date,
    ADD COLUMN confirmed_on date;

-- Draft replacement and amendment insert new lines. A receipt or a
-- supersession must never rewrite a promise on a historical line.
CREATE TRIGGER supply_chain_purchasing_order_lines_keep_dates
    BEFORE UPDATE OF requested_on, confirmed_on ON supply_chain_purchasing_order_lines
    FOR EACH ROW WHEN (OLD.requested_on IS DISTINCT FROM NEW.requested_on
                    OR OLD.confirmed_on IS DISTINCT FROM NEW.confirmed_on)
    EXECUTE FUNCTION supply_chain_purchasing_refuse_change();
