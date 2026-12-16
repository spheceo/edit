//! What a graphic says about this video's people (content_audit.test.ts).

use std::collections::{HashMap, HashSet};

use serde_json::{json, Value};

use super::Edit;
use crate::checks::content::{issues, strings_in_effect};
use crate::checks::kind_of;
use crate::checks::view::View;

/// An edit of the Rasmussen case, with a coded graphic `card` from 0 to 240.
fn case() -> Edit {
    let mut edit = Edit::new("interrogation");
    edit.value["people"] = json!([
        { "id": "p1", "name": "Sherri Rasmussen", "label": "Sherri:", "role": "victim", "color": "#e57e00" },
        { "id": "p2", "name": "Stephanie Lazarus", "label": "Stephanie:", "role": "suspect", "color": "#ffff00" },
    ]);
    edit.media("g", "video", "card", 8.0, json!({ "effect": "card" }))
        .clip("video", "card", "v2", (0, 240), json!({ "media": "g" }));
    edit
}

fn found(edit: &Edit, page: &str, others: &[&str], kind: &str) -> Vec<Value> {
    let project = edit.project();
    let pages = HashMap::from([("card".to_owned(), page.to_owned())]);
    let others: HashSet<String> = others.iter().map(|one| (*one).to_owned()).collect();
    issues(&View::new(&project), &pages, &edit.heard, "", &others)
        .into_iter()
        .filter(|issue| kind_of(issue) == kind)
        .collect()
}

#[test]
fn a_verdict_beside_the_victim_is_flagged_and_the_victim_as_the_count_is_right() {
    let mut edit = case();
    let text = |text: &str| json!({ "text": text });
    edit.clip(
        "text",
        "bad",
        "v3",
        (30, 120),
        text("Pleaded guilty:\nSherri Rasmussen"),
    )
    .clip(
        "text",
        "good",
        "v3",
        (150, 120),
        text("Stephanie Lazarus\nConvicted of murdering Sherri Rasmussen"),
    )
    .clip(
        "text",
        "later",
        "v3",
        (300, 120),
        text("Guilty.\nSherri Rasmussen's family wept."),
    );
    let wrong = found(&edit, "", &[], "charge_victim_verdict");
    assert_eq!(wrong.len(), 1, "{wrong:?}");
    assert_eq!(
        (&wrong[0]["clip"], &wrong[0]["victim"]),
        (&json!("bad"), &json!("Sherri Rasmussen"))
    );
    assert!(wrong[0]["fix"]
        .as_str()
        .unwrap()
        .contains("Stephanie Lazarus"));
    edit.remove("bad");
    let coded = r#"<script>const lines = ["Convicted:", "Sherri Rasmussen"];</script>"#;
    assert_eq!(found(&edit, coded, &[], "charge_victim_verdict").len(), 1);
}

#[test]
fn a_graphic_naming_another_cases_people_is_flagged_and_this_cases_names_arent() {
    let mut edit = case();
    edit.value["script"] = json!({ "source": "doc", "blocks": [{ "kind": "narration", "text": "Stephanie Lazarus was questioned in Los Angeles." }] });
    let kind = "graphic_foreign_names";
    let set = r#"<script>const victim = "John Ruetten"; const location = 'Van Nuys'; const title = "Stephanie Lazarus";</script>"#;
    assert_eq!(
        found(&edit, set, &[], kind)[0]["names"],
        json!(["John Ruetten", "Van Nuys"])
    );
    assert!(found(
        &edit,
        r#"<script>const victim = "Stephanie Lazarus";</script>"#,
        &[],
        kind
    )
    .is_empty());
    // A free phrase counts only when the channel's other edits name it.
    let free = r#"<script>const title = "John Ruetten"; const town = "Van Nuys"; const charge = "Convicted of First Degree Murder"; const penalty = "Life Without Parole";</script>"#;
    assert!(found(&edit, free, &[], kind).is_empty());
    assert_eq!(
        found(&edit, free, &["john ruetten", "van nuys"], kind)[0]["names"],
        json!(["John Ruetten", "Van Nuys"])
    );
}

#[test]
fn an_effects_shown_words_are_read_and_its_names_for_things_arent() {
    let page = r#"<h1>File Viewer</h1><style>.big { color: red }</style><script>fontFamily="Geist Mono"; kind="dead"; src="./shot.png"; victim="Mary Smith"; el.innerHTML = `<b>One
        Two</b>`;</script>"#;
    let words = strings_in_effect(page);
    for shown in ["File Viewer", "Geist Mono", "victim=\"Mary Smith\""] {
        assert!(words.iter().any(|word| word == shown), "{words:?}");
    }
    for hidden in ["dead", "shot.png", "color"] {
        assert!(!words.iter().any(|word| word.contains(hidden)), "{words:?}");
    }
}

#[test]
fn a_graphic_with_type_under_20_px_at_1080p_is_flagged_with_its_smallest_size() {
    let edit = case();
    let kind = "effect_small_text";
    let css = "<style>.tag { font-size: 13px } h2 { font-size: 48px }</style>";
    assert_eq!(found(&edit, css, &[], kind)[0]["size"], 13.0);
    let script = r#"ctx.font = "600 18px Inter"; el.style.fontSize = "24px";"#;
    assert_eq!(found(&edit, script, &[], kind)[0]["size"], 18.0);
    assert!(found(&edit, "<style>h2 { font-size: 48px }</style>", &[], kind).is_empty());
}
