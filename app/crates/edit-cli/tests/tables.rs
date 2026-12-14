//! Every listing fits an 80-column terminal: long names, keys and reasons are cut (or their columns left out) so a
//! row stays one line; in a pipe (`ANY`) nothing is cut.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

use edit_cli::commands::host::{jobs_table, projects_table};
use edit_cli::commands::script::scripts_table;
use edit_cli::commands::teaching::{calls_text, channels_table, check_text};
use edit_cli::commands::thumbs::{ideas_table, thumbs_table};
use edit_cli::json::J;
use edit_cli::obj;
use edit_cli::table::{chars, ANY};
use edit_cli::words::now_ms;

const LONG: &str =
    "A very long name about a bodycam video that keeps going well past any terminal's width";

fn fits(what: &str, text: &str) {
    for line in text.lines() {
        assert!(chars(line) <= 80, "{what}: {} columns: {line}", chars(line));
    }
}

fn names() -> Vec<(String, String)> {
    vec![(
        "ch-1".to_owned(),
        "Sam's Compilations and Other Long Channel Names".to_owned(),
    )]
}

#[test]
fn listings_fit_eighty_columns() {
    let now = now_ms();
    let projects: Vec<J> = (0..3)
        .map(|at| obj! { "id" => format!("proj-{at}"), "name" => LONG, "channel" => "ch-1", "cloud" => true, "here" => at != 1, "locked_by" => J::Null, "modified_ms" => now - 120_000.0, "machines" => J::Arr(vec![obj! { "machine" => "Someone's MacBook Pro M4 Max", "bytes" => 1.0, "complete" => false }]) })
        .collect();
    fits("projects", &projects_table(&projects, &names(), 80));

    let scripts: Vec<J> = (0..3)
        .map(|at| obj! { "id" => format!("6f1c2a9e-1d2b-4c3d-8e9f-0a1b2c3d4e5{at}"), "short" => format!("abcd{at}"), "title" => LONG, "channel" => "ch-1", "status" => "ready", "proposalsCount" => 2, "reviewUrl" => "https://review.example.com/s/0123456789abcdef0123", "updatedAt" => J::Null })
        .collect();
    fits("scripts", &scripts_table(&scripts, 80, &names()));

    let jobs = vec![
        obj! { "key" => "export:proj-0001-alpha-with-a-long-id", "short" => "abcde", "state" => "running", "step" => "encoding the chapters of a very long video", "progress" => 0.42, "eta_s" => 1020.0, "updated_ms" => now - 60_000.0 },
        obj! { "key" => "archive:p1:/Users/someone/Movies/exports/a/very/deep/folder/file.zip", "short" => "abcde", "state" => "failed", "error" => LONG, "updated_ms" => now - 30_000.0 },
    ];
    let listed = jobs_table(&jobs, 80, 3);
    fits("jobs", &listed);
    assert!(
        listed.contains("export:proj-0001"),
        "a job's key stays readable: {listed}"
    );

    let channels: Vec<J> = (0..3).map(|at| obj! { "key" => format!("ch-{at}"), "title" => LONG, "handle" => "averyveryverylonghandlename", "group" => "true-crime-group", "archived" => at == 2 }).collect();
    fits("channels", &channels_table(&channels, 80));

    let rows: Vec<J> = (0..2).map(|at| obj! { "id" => format!("th-{at}abcdef"), "updatedAt" => now, "summary" => obj! { "title" => LONG, "channel" => "ch-1", "run" => "running", "step" => "drawing the faces and the arrows" } }).collect();
    fits("thumbs", &thumbs_table(&rows, &names(), 80));
    let ideas: Vec<J> = (0..2).map(|at| obj! { "id" => format!("idea-{at}"), "updatedAt" => now, "place" => obj! { "list" => "Approved by the team" }, "summary" => obj! { "title" => LONG, "channel" => "ch-1", "status" => "new", "run" => "failed", "step" => "reading the article" } }).collect();
    fits("ideas", &ideas_table(&ideas, &names(), 80));

    let calls = vec![
        obj! { "at" => now, "tool" => "remember", "name" => "pacing", "status" => "saved", "result" => "Saved pacing v3 to the channel", "what" => LONG, "quote" => LONG },
    ];
    fits("teaching calls", &calls_text(&calls, 80));
    let check = obj! { "project" => obj! { "name" => LONG, "short" => "abcde" }, "channel" => obj! { "title" => "Female Felons" }, "from" => "here", "findings" => J::Arr(vec![obj! { "status" => "clashes", "said" => "11-26 14:03", "instruction" => LONG, "lesson" => "pacing", "line" => LONG, "why" => LONG }]) };
    fits("lessons check", &check_text(&check, 80));
}

#[test]
fn a_pipe_keeps_lines_whole() {
    let projects = vec![
        obj! { "id" => "proj-1", "name" => LONG, "channel" => "ch-1", "cloud" => true, "here" => true, "modified_ms" => now_ms(), "machines" => J::Arr(Vec::new()) },
    ];
    assert!(projects_table(&projects, &names(), ANY).contains(LONG));
}
