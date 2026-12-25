//! Edit starting again while a paid request is unanswered. Its own test binary: what's counted and held (paid.rs) is
//! the whole process's.
#![allow(clippy::unwrap_used)]

use std::sync::Arc;
use std::time::Duration;

const QUIT: Duration = Duration::from_secs(6);

#[tokio::test]
async fn a_restart_notes_the_graphics_first_and_waits_for_a_paid_answer() {
    let home = tempfile::tempdir().unwrap();
    let web = tempfile::tempdir().unwrap();
    std::fs::write(web.path().join("index.html"), "<!doctype html>").unwrap();
    let mut config = edit_server::Config::new(home.path());
    config.port = 0;
    config.web = Some(web.path().to_path_buf());
    let server = edit_server::serve(config).await.unwrap();
    let app = Arc::clone(&server.app);
    let paid = edit_server::paid::enter().await;
    assert_eq!(server.stop_within(QUIT), QUIT, "Quit waits for none");

    let drawing = app.effects.renders.begin_preparation("p1").unwrap();
    edit_server::update::restart_into(&app, "edit".into(), "it updated to nightly-9");
    assert!(server.stop_within(QUIT) >= QUIT + Duration::from_secs(120));

    let stopping = tokio::spawn(server.stop());
    let note = home.path().join("renders-paused.json");
    tokio::time::timeout(Duration::from_secs(5), async {
        while !note.exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("noted while the paid request is still out");
    assert_eq!(std::fs::read_to_string(&note).unwrap(), r#"["p1"]"#);
    assert!(!stopping.is_finished(), "it waits for the answer");

    drop(drawing);
    drop(paid);
    tokio::time::timeout(Duration::from_secs(30), stopping)
        .await
        .expect("it stops once answered")
        .unwrap();

    // The next run knows why this one ended, once; a run that never quit is told as that (#241).
    let why = || edit_server::config::take_last_stop(home.path());
    assert_eq!(why().as_deref(), Some("it updated to nightly-9"));
    assert_eq!(why(), None);
    edit_server::config::mark_running(home.path(), 7700, "t");
    assert!(why().unwrap().contains("stopped without quitting"));
}
