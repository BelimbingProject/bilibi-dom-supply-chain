//! The PDF engine the walkthrough's print steps need. Base Artifacts looks for
//! the executable named by the `pdf.chromium.binary` setting (default: a
//! `chromium` on `PATH`); `WALKTHROUGH_CHROMIUM` names another one.
use bilibi_database::{Db, Error, Result};

const VARIABLE: &str = "WALKTHROUGH_CHROMIUM";

/// Writes `WALKTHROUGH_CHROMIUM`, when set, to the disposable database's
/// `pdf.chromium.binary` setting.
pub(crate) async fn configure(db: &mut Db) -> Result<()> {
    let Ok(binary) = std::env::var(VARIABLE) else {
        return Ok(());
    };
    db.get()
        .await?
        .execute(
            "INSERT INTO base_settings (key, tenant_id, scope_type, scope_id, value, is_encrypted) \
             VALUES ('pdf.chromium.binary', 0, 'global', 0, to_jsonb($1::text), false) \
             ON CONFLICT (key, tenant_id, scope_type, scope_id) DO UPDATE SET value = EXCLUDED.value",
            &[&binary],
        )
        .await?;
    println!("PDF engine from {VARIABLE}: {binary}");
    Ok(())
}

/// For `map_err` on a print step: names the step and the error it returned
/// before the walkthrough stops on it, with what a print step needs.
pub(crate) fn named(step: &'static str) -> impl Fn(Error) -> Error {
    move |error| {
        eprintln!(
            "WALKTHROUGH PRINT STEP FAILED ({step}): {error} Print steps need a \
             Chromium executable: put `chromium` on PATH or set {VARIABLE} to its absolute path."
        );
        error
    }
}
