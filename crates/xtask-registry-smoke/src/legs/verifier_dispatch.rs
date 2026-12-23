//! The cron's verifier dispatch against the mock GitHub App
//! (`api/src/glue/verifier_dispatch.rs`). The mock takes a token
//! request only for a JWT that verifies against its public key, so an
//! accepted dispatch also shows the runtime's signature.

use anyhow::{Result, bail};

use crate::context::Smoke;
use crate::legs::finale::BREAKER_CRON;
use crate::servers::{d1, d1_rows};
use crate::step;

/// Dispatches per unchanged pending set
/// (`api/src/verifier_dispatch.rs`, `MAX_DISPATCHES`).
const CAP: u64 = 3;

/// Runs after the verification driver, which leaves the publish leg's
/// confusable twin pending for the operator: the passes here see one
/// unchanged pending set.
///
/// # Errors
///
/// The first failed check.
pub fn run(smoke: &mut Smoke) -> Result<()> {
    step("a refused verifier dispatch is not counted, and the next pass tries again");
    let pending = d1_rows(
        "SELECT 1 FROM revisions WHERE verification = 'pending' AND stored_at IS NOT NULL",
    )?;
    if pending.is_empty() {
        bail!("no upload is pending for the cron to dispatch for");
    }
    d1("DELETE FROM meta WHERE key = 'verifier_dispatch';")?;
    let (accepted, refused) = smoke.dispatches()?;
    smoke.answer_dispatches("refuse")?;
    for pass in 1..=2 {
        smoke.check(BREAKER_CRON, &[200])?;
        let counted = smoke.dispatches()?;
        if counted != (accepted, refused + pass) {
            bail!("refused pass {pass} left the dispatch counts at {counted:?}");
        }
    }
    smoke.answer_dispatches("accept")?;

    step("each pass dispatches the verifier once, up to the cap for an unchanged pending set");
    for pass in 1..=CAP + 1 {
        smoke.check(BREAKER_CRON, &[200])?;
        let counted = smoke.dispatches()?;
        if counted != (accepted + pass.min(CAP), refused + 2) {
            bail!("pass {pass} left the dispatch counts at {counted:?}");
        }
    }
    Ok(())
}
