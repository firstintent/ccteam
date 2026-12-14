//! V0.6.6 F173 — advise-ledger (`<ccteam_root>/cost-budget.json`) row
//! round-trip: the schema the cost rollup (advise_vote + doctor
//! --check-cost-orphan) reads.

use ccteam_core::advise::{append_budget_ledger_row, load_budget_ledger, sum_advise_today};
use ccteam_core::AgentVendor;
use ccteam_core::Vendor;

/// `append_budget_ledger_row` round-trips through disk and the 24h sum
/// reflects the new rows.
#[test]
fn append_budget_ledger_row_round_trips_through_disk() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    append_budget_ledger_row(root, AgentVendor::Codex, 0.0050).unwrap();
    append_budget_ledger_row(root, AgentVendor::Codex, 0.0050).unwrap();
    let ledger = load_budget_ledger(root).unwrap();
    let codex_rows: Vec<_> = ledger
        .samples
        .iter()
        .filter(|s| matches!(s.vendor, Vendor::Codex))
        .collect();
    assert_eq!(codex_rows.len(), 2);
    let total = sum_advise_today(&ledger);
    assert!(
        (total - 0.0100).abs() < 1e-9,
        "expected 0.0100 total, got {total}"
    );
}
