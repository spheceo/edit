//! Remote reads must fail before listing cloud objects, even if a retained admin flag outlives the session.
#![allow(clippy::indexing_slicing)]
mod common;

use common::{Client, Home};
use edit_server::{log_read, problem_reports};

#[tokio::test]
async fn reading_other_macs_requires_both_sign_in_and_admin() {
    let home = Home::new();
    let client = Client::open(&home);
    let accounts = &client.app.accounts;
    for signed_in in [false, true] {
        accounts.signed_in_for_tests(&[], !signed_in);
        if signed_in {
            accounts.hold_token_for_tests("test-access");
        }
        let refused = if signed_in {
            "test@example.com isn't an admin: only an admin reads another computer's log"
        } else {
            log_read::NOT_SIGNED_IN
        };
        for path in [
            "/api/host/logs?mac=studio",
            "/api/trace/timeline?id=job&mac=studio",
            "/api/trace/timings?mac=studio",
        ] {
            assert_eq!(client.get(path).await.json()["error"], refused, "{path}");
        }
        for path in ["/api/reports", "/api/reports/latest"] {
            assert_eq!(
                client.get(path).await.json()["error"],
                problem_reports::ADMINS_ONLY,
                "{path}"
            );
        }
    }
    assert_eq!(
        client
            .get("/api/host/logs?mac=&grep=rare-fixture")
            .await
            .json()["matched"],
        0
    );
}
