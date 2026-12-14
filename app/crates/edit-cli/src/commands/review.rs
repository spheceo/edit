//! `edit review` (cli_review.ts): work on a review after its export exists. `upload` shares the newest whole export
//! again without exporting again (a cloud failure during a share no longer costs another export); `pull` downloads
//! the exact review copy a reviewer is shown, and `pull --full` the newest export only the cloud still holds (#165).

use crate::client::Client;
use crate::flags::Flags;
use crate::json::J;
use crate::short_id::encode;
use crate::{obj, out, Fail, Res};

pub const USAGE: &str = "use edit review upload <project>, or edit review pull <project> [--full] (--full: the newest export only the cloud still holds, at full quality)";

/// `edit review upload|pull <project> [--full]`.
pub async fn run(client: &Client, args: &[String]) -> Res<()> {
    let given = Flags::parse(args);
    if given.want_help() {
        out(USAGE);
        return Ok(());
    }
    let [what, query] = given.rest.as_slice() else {
        return Err(Fail::new(USAGE));
    };
    if what != "upload" && what != "pull" {
        return Err(Fail::new(USAGE));
    }
    given.check(&["full"], USAGE)?;
    let project = client.resolve_project(query).await?;
    let id = encode(&project.id);
    if what == "pull" && given.has("full") {
        let done = client
            .api(
                "POST",
                &format!("/api/projects/{id}/exports/fetch"),
                Some(&obj! {}),
            )
            .await?;
        out(&if given.json {
            done.pretty()
        } else {
            format!("Brought the export back: {}", done.get("path").text())
        });
        return Ok(());
    }
    if what == "pull" {
        let done = client
            .api(
                "POST",
                &format!("/api/projects/{id}/review/pull"),
                Some(&obj! {}),
            )
            .await?;
        out(&if given.json {
            done.pretty()
        } else {
            format!(
                "Pulled the review's v{} file: {}",
                done.get("version").cell(),
                done.get("path").text()
            )
        });
        return Ok(());
    }
    let exports = client
        .api("GET", &format!("/api/projects/{id}/exports"), None)
        .await
        .unwrap_or(J::Arr(Vec::new()));
    let newest = exports
        .arr()
        .iter()
        .filter(|one| one.get("whole").is_true() && !one.get("missing").is_true())
        .max_by(|a, b| {
            a.get("finished_ms")
                .num()
                .unwrap_or(0.0)
                .total_cmp(&b.get("finished_ms").num().unwrap_or(0.0))
        });
    let Some(newest) = newest else {
        return Err(Fail::new(format!(
            "no whole export of {} is on this computer: export it first, or fetch its cloud copy",
            project.name
        )));
    };
    let path = newest.get("path").text();
    let done = client
        .api(
            "POST",
            &format!("/api/projects/{id}/review/share"),
            Some(&obj! { "path" => path }),
        )
        .await?;
    out(&if given.json {
        done.pretty()
    } else if let Some(url) = done.get("url").str() {
        format!(
            "Uploaded as v{} on the review link: {url}",
            done.get("version").cell()
        )
    } else {
        format!("Uploading {path} to the review link (edit jobs follows it)")
    });
    Ok(())
}
