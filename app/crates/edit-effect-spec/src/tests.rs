use super::*;
use serde_json::json;

fn page(script: &str) -> Files {
    Files::from([(
        PAGE.into(),
        format!("<!doctype html><body><script>{script}</script>"),
    )])
}

#[test]
fn no_op_preserves_page_and_keeps_controls_out_of_content() {
    let files = page(
        r#"const DATE='March 15'; // day spoken
const DURATION_FRAMES=105;
const FPS=30;
const DARKEN=true;
const W=1920, H=1080;
const TEXT='internal';
window.seek=t=>draw(DATE);"#,
    );
    let sheet = Sheet::open(files.clone()).unwrap();
    let content = sheet.describe(false, None).unwrap();
    assert_eq!(content["values"], json!({"date":"March 15"}));
    assert_eq!(content["controls"], json!(["darken", "durationFrames"]));
    assert!(!content.to_string().contains("window.seek"));
    let view = sheet.describe(true, None).unwrap();
    assert_eq!(view["fields"]["date"]["hint"], "day spoken");
    assert_eq!(view["fields"]["durationFrames"]["type"], "integer");
    let output = sheet.compile().unwrap();
    assert_eq!(output[PAGE], files[PAGE]);
    let reread = Sheet::open(output.clone()).unwrap();
    assert_eq!(reread.compile().unwrap(), output);
    assert_eq!(reread.values(), sheet.values());
}

#[test]
fn new_settings_are_literal_data_only_and_preserve_the_renderer() {
    let files = page(
        r#"const SETTINGS={text:'a', seconds:2, image:'first.png', points:[{x:.25,y:-5,at:80 / 30}], optional:null, computed:makeTitle()};
const VS="renderer internal"; function draw(){ const TITLE="internal"; }"#,
    );
    let mut sheet = Sheet::open(files).unwrap();
    assert_eq!(sheet.fields().len(), 5);
    assert!(sheet.values().get("computed").is_none());
    let text = "She said \"yes\".\n</sCript><script>bad()</script><!-- & \u{2028}🐈";
    sheet
        .set(&json!({"text":text,"image":"second.jpg","points.0.x":0.73}))
        .unwrap();
    assert_eq!(sheet.media(true).unwrap()["image"], "second.jpg");
    let out = sheet.compile().unwrap();
    assert!(!out[PAGE].contains("</sCript>"));
    assert_eq!(out[PAGE].matches("<script>").count(), 1);
    assert!(out[PAGE].contains("computed:makeTitle()"));
    assert!(out[PAGE].contains("x:0.73,y:-5,at:80 / 30"));
    assert!(out[PAGE].contains("const VS=\"renderer internal\""));
    let second = Sheet::open(out).unwrap();
    assert_eq!(second.values()["points"][0]["x"], 0.73);
    assert_eq!(second.values()["points"][0]["at"], 80. / 30.);
    assert_eq!(second.values()["text"], text);
    assert_eq!(second.fields()["text"].default, "a");
    assert!(second.media(true).unwrap().is_empty());
}

#[test]
fn typed_validation_and_bad_batches_never_partly_apply() {
    let original = page(
        "const SETTINGS={title:'One',seconds:3,frames:90,bg:'a.jpg',list:[{x:1}],opacity:0.2};",
    );
    let mut sheet = Sheet::open(original).unwrap();
    let before = sheet.compile().unwrap();
    for bad in [
        json!({"title":"Two","unknown":"Oops"}),
        json!({"title":30}),
        json!({"seconds":0}),
        json!({"frames":0.7}),
        json!({"opacity":1.01}),
        json!({"list.2.x":4}),
        json!({"list.0.xxx":1}),
        json!({"list.0.x":"two"}),
        json!({"list.0":{},"list.0.x":1}),
        json!({"list.-":{"__proto__":{}}}),
        json!({"list.0.constructor":2}),
        json!({"bg":"../a.jpg"}),
        json!({"bg":"https://external.com/a.jpg"}),
        json!({"bg":"/root/a.jpg"}),
        json!({"bg":"..%2fphoto.png"}),
        json!({"bg":"./hidden.html"}),
        json!({"bg":"folder\\image.jpg"}),
        json!({"bg":"image.jpg?x"}),
        json!({"bg":"image.js"}),
    ] {
        assert!(sheet.set(&bad).is_err(), "{bad}");
        assert_eq!(sheet.compile().unwrap(), before);
    }
}

#[test]
fn captions_stay_out_of_context_until_selected() {
    let mut files = page("const FPS=30;window.duration=window.CLIP_FRAMES/FPS;");
    files
        .get_mut(PAGE)
        .unwrap()
        .push_str("<script src='lines.js'></script>");
    let rows = (0..300)
        .map(|i| json!([i, i + 1, format!("Caption {i}")]))
        .collect::<Vec<_>>();
    files.insert(
        "lines.js".into(),
        format!("window.CLIP_FRAMES=301;\nwindow.LINES={};", json!(rows)),
    );
    let mut sheet = Sheet::open(files.clone()).unwrap();
    let main = sheet.describe(false, None).unwrap();
    assert!(main.to_string().len() < 700);
    assert_eq!(main["more"]["lines"]["count"], 300);
    assert_eq!(
        sheet.describe(false, Some("lines.230.2")).unwrap()["values"]["lines.230.2"],
        "Caption 230"
    );
    sheet.set(&json!({"lines.230.2":"New caption"})).unwrap();
    let out = sheet.compile().unwrap();
    assert_eq!(out[PAGE], files[PAGE]);
    assert_eq!(
        out["lines.js"],
        files["lines.js"].replace("Caption 230", "New caption")
    );
}

#[test]
fn dependent_text_marks_and_word_timing_change_together() {
    let mut sheet = Sheet::open(page(
        r#"
        const SETTINGS={text:"ONE TWO",red:["ONE","TWO"],
          words:"One two",wordsAt:[10,20],start:0,end:30,
          post:{text:"The first",highlight:["first"]}};
        function colour() {return rest.toUpperCase().indexOf(want.toUpperCase());}
        function display() {return POST.highlight.filter(Boolean);}
        function mismatch() {return list.length !== WORDS_AT.length;}
    "#,
    ))
    .unwrap();
    for (patch, hint) in [
        (json!({"text":"Two one"}), "red.1"),
        (json!({"post.text":"The second"}), "post.highlight.0"),
        (json!({"words":"One two three"}), "wordsAt"),
        (json!({"wordsAt":[10,9]}), "wordsAt"),
        (json!({"wordsAt":[10,30]}), "wordsAt"),
    ] {
        let error = sheet.set(&patch).unwrap_err();
        assert!(error.contains(hint), "{error}");
    }
    sheet
        .set(&json!({
            "text":"Two one","red":["two"],
            "post.text":"The second","post.highlight":["second"],
            "words":"One two three","wordsAt":[10,20,25]
        }))
        .unwrap();
    assert_eq!(
        sheet.values(),
        Sheet::open(sheet.compile().unwrap()).unwrap().values()
    );
}

#[test]
fn caption_rows_explain_frame_units_and_reject_missing_words() {
    let mut files = page(
        r#"
        for (const [a, b, text, colour, cx0, cy, kind, wordAt] of window.LINES){}
        for (const [s, d, text] of window.SUBS){}
    "#,
    );
    files
        .get_mut(PAGE)
        .unwrap()
        .push_str("<script src='lines.js'></script><script src='subs.js'></script>");
    files.insert(
        "lines.js".into(),
        "window.CLIP_FRAMES=40;window.LINES=[[0,32,'Word','blue',960,965,'words',[0]]];".into(),
    );
    files.insert("subs.js".into(), "window.SUBS=[[50,20,'Text']];".into());
    let mut sheet = Sheet::open(files).unwrap();
    assert!(
        sheet.describe(true, None).unwrap()["fields"]["subs"]["hint"]
            .as_str()
            .unwrap()
            .contains("duration")
    );
    for bad in [
        json!({"lines.0.2":"Two words"}),
        json!({"lines.0.1":41}),
        json!({"lines.0.6":"typo"}),
        json!({"subs.0.1":0}),
        json!({"subs.-":[5,10]}),
    ] {
        assert!(sheet.set(&bad).is_err(), "{bad}");
    }
    sheet
        .set(&json!({"lines.0.2":"Two words","lines.0.7":[0,20],"subs.0.2":"The line"}))
        .unwrap();
    assert_eq!(
        sheet.values(),
        Sheet::open(sheet.compile().unwrap()).unwrap().values()
    );
}

#[test]
fn the_icon_picker_exposes_the_renderers_choices() {
    let mut sheet=Sheet::open(page(r#"const SETTINGS={icon:'camera'};
        const ICONS = ["camera","phone"]; if(!ICONS.includes(SETTINGS.icon)) throw Error('invalid');"#)).unwrap();
    assert_eq!(
        sheet.describe(true, None).unwrap()["fields"]["icon"]["choices"],
        json!(["camera", "phone"])
    );
    assert!(sheet.set(&json!({"icon":"unknown"})).is_err());
    sheet.set(&json!({"icon":"phone"})).unwrap();
}

#[test]
fn direct_json_and_source_edits_are_reconciled_and_conflicts_are_visible() {
    let sheet = Sheet::open(page("const SETTINGS={text:'A',size:20};")).unwrap();
    let mut rendered = sheet.compile().unwrap();
    rendered.insert(VALUES.into(), json!({"text":"B","size":20}).to_string());
    let read = Sheet::open(rendered.clone()).unwrap();
    assert!(read.pending());
    assert!(read.describe(false, None).unwrap()["pending"].is_string());
    let after = read.compile().unwrap();
    assert!(!Sheet::open(after.clone()).unwrap().pending());
    assert!(after[PAGE].contains("text:\"B\""));
    rendered.insert(
        PAGE.into(),
        "<script>const SETTINGS={text:'C',size:20};</script>".into(),
    );
    assert!(Sheet::open(rendered.clone()).is_err());
    rendered.insert(VALUES.into(), json!({"text":"A","size":20}).to_string());
    let from_code = Sheet::open(rendered).unwrap().compile().unwrap();
    assert!(from_code[VALUES].contains("\"C\""));
    let mut foreign = page("const SETTINGS={};");
    foreign.insert(SPEC.into(), r#"{"version":5,"unrelated":true}"#.into());
    assert!(Sheet::open(foreign).is_err());
}

#[test]
fn local_media_slots_and_structured_edits_preserve_the_composition() {
    let mut sheet = Sheet::open(page(
        r#"const SETTINGS={
        avatar:"portrait", items:[{img:'portrait'}], files:{portrait:"old.jpg"},
        post:{name:"Name",text:"Words"},text:"Name",numbers:[1,2]};"#,
    ))
    .unwrap();
    for bad in [
        json!({"avatar":"new.jpg"}),
        json!({"items.0.img":"absent"}),
        json!({"items.-":{"img":"absent"}}),
        json!({"items.-":{"img":"new.jpg"}}),
        json!({"items":[{"img":"portrait"},{"img":"absent"}]}),
        json!({"files":{"other":"new.png"}}),
        json!({"files.portrait":"https://away/image.jpg"}),
        json!({"files.other":34}),
        json!({"post":{"name":"Something"}}),
        json!({"post":{"name":"Something","text":1}}),
        json!({"post":{"name":"Something","text":"OK","typo":2}}),
        json!({"numbers.1":null}),
    ] {
        assert!(sheet.set(&bad).is_err(), "{bad}");
        assert!(!sheet.pending());
    }
    sheet
        .set(
            &json!({"files.portrait":"new.jpg","files.other":"newer.png","items.0.img":"other",
        "post.text":"Changed", "text":"The exhibit was called image.jpg"}),
        )
        .unwrap();
    // A row added with its picture, in the same change or with one already there.
    sheet
        .set(&json!({"items.-":{"img":"third"},"files.third":"third.png"}))
        .unwrap();
    sheet.set(&json!({"items.-":{"img":"other"}})).unwrap();
    assert_eq!(sheet.values()["avatar"], "portrait");
    assert_eq!(sheet.values()["post"]["name"], "Name");
    assert_eq!(sheet.media(true).unwrap().len(), 3);
    assert_eq!(
        sheet.values(),
        Sheet::open(sheet.compile().unwrap()).unwrap().values()
    );
    sheet
        .set(&json!({"files.portrait":{"src":"footage.mp4","start":0.4,"at":0.3,"speed":1.5}}))
        .unwrap();
    assert_eq!(
        sheet.media(true).unwrap()["files.portrait.src"],
        "footage.mp4"
    );
    assert!(sheet.set(&json!({"files.portrait.speed":0})).is_err());
    assert!(sheet.set(&json!({"files.portrait.start":-1})).is_err());
    assert!(sheet.set(&json!({"files.portrait":"new.jpg"})).is_ok());
}

#[test]
fn changing_a_post_explains_the_stale_highlight_instead_of_blank_frames() {
    let mut sheet=Sheet::open(page("const SETTINGS={text:'The old post',seconds:4,marks:[['old',1,2]],style:'red',handle:'example',stats:[]};")).unwrap();
    let err = sheet.set(&json!({"text":"The new post"})).unwrap_err();
    assert!(err.contains("marks.0.0") && err.contains("old"));
    assert!(!sheet.pending());
    sheet
        .set(&json!({"text":"The new post","marks.0.0":"NEW"}))
        .unwrap();
    assert!(sheet.set(&json!({"marks.0.2":5})).is_err());
    assert!(sheet.set(&json!({"style":"purple"})).is_err());
    sheet
        .set(&json!({"text":"Another post","marks":[]}))
        .unwrap();
    assert_eq!(
        sheet.values(),
        Sheet::open(sheet.compile().unwrap()).unwrap().values()
    );
}

#[test]
fn highlight_and_focus_must_fit_the_new_screenshot() {
    let mut sheet = Sheet::open(page("const SETTINGS={screenshot:'page.png',focus:[320,180],highlight:{at:9,draw:5,lines:[[100,50,300,48]]}};function roughMarker(rect){}")).unwrap();
    assert!(sheet.check_screenshot(400, 240).is_ok());
    assert!(sheet
        .check_screenshot(399, 240)
        .unwrap_err()
        .contains("highlight.lines.0"));
    assert!(sheet
        .check_screenshot(400, 180)
        .unwrap_err()
        .contains("focus"));
    sheet.set(&json!({"highlight.lines.0.2":0})).unwrap();
    assert!(sheet.check_screenshot(400, 240).is_err());
    sheet.set(&json!({"highlight":null,"focus":null})).unwrap();
    assert!(sheet.check_screenshot(20, 20).is_ok());
    assert!(Sheet::open(sheet.compile().unwrap()).is_ok());
}

#[test]
fn compositor_titles_use_the_same_short_content_view_and_keep_no_op_bytes() {
    let scene = r#"{ "width": 1920, "height":1080, "fps":29.97, "duration":3,
        "layers":[{"kind":"solid","color":[0,0,0,1]},{"kind":"text","text":"A","from":0.5}] }"#;
    let mut sheet = Sheet::open(Files::from([(SCENE.into(), scene.into())])).unwrap();
    assert_eq!(sheet.compile().unwrap()[SCENE], scene);
    let read = sheet.describe(false, None).unwrap();
    assert_eq!(read["values"], json!({"layers.1.text":"A"}));
    sheet
        .set(&json!({"layers.1.text":"A new title","duration":4}))
        .unwrap();
    let checked = Sheet::open(sheet.compile().unwrap()).unwrap();
    assert_eq!(checked.values()["layers"][1]["text"], "A new title");
    assert_eq!(checked.values()["layers"][1]["from"], 0.5);
    assert_eq!(checked.values()["fps"], 29.97);
    assert!(!checked.pending());
}

#[test]
fn teachers_can_narrow_the_declared_controls() {
    let mut files = Sheet::open(page("const SETTINGS={text:'A',mode:'in',size:10};"))
        .unwrap()
        .compile()
        .unwrap();
    let mut spec: Value = serde_json::from_str(&files[SPEC]).unwrap();
    spec["fields"]["text"]["maxLength"] = json!(3);
    spec["fields"]["mode"]["choices"] = json!(["in", "out"]);
    spec["fields"]["size"]["min"] = json!(8);
    spec["fields"]["size"]["max"] = json!(30);
    files.insert(SPEC.into(), spec.to_string());
    let mut sheet = Sheet::open(files).unwrap();
    for bad in [
        json!({"size":7}),
        json!({"size":31}),
        json!({"mode":"sideways"}),
        json!({"text":"Four"}),
    ] {
        assert!(sheet.set(&bad).is_err());
    }
    sheet
        .set(&json!({"size":26,"mode":"out","text":"OK"}))
        .unwrap();
    assert!(Sheet::open(sheet.compile().unwrap()).is_ok());
}

#[test]
fn pre_spec_desktops_use_explicit_coordinates_pair_overlap_and_layers() {
    let files = page(
        r#"
const SETTINGS={seconds:12,windows:[{app:'photo_viewer',picture:'a.jpg',at:2}]};
function layout(given,index,sized,laid) {
    const spec={z: given.z ?? index,};
    sized.forEach(keepInside);
    const ox = (p.w + q.w) / 2 + gap - Math.abs(p.cx - q.cx);
    { const laid = sized.map(x=>x); }
    return laid[a].spec.z - laid[b].spec.z;
}"#,
    );
    let mut sheet = Sheet::open(files.clone()).unwrap();
    assert_eq!(sheet.compile().unwrap()[PAGE], files[PAGE]);
    for bad in [
        json!({"windows.0.x":1.01}),
        json!({"windows.0.width":0}),
        json!({"windows.0.at":12}),
        json!({"windows.-":{"app":"notepad","lines":[false]}}),
        json!({"windows.0.overlapWith":[1]}),
        json!({"windows.0.overlapWith":[0],"windows.0.z":2}),
        json!({"windows.-":{"app":"notepad","lines":["note"],"overlapWith":[0],"z":0}}),
    ] {
        assert!(sheet.set(&bad).is_err(), "{bad}");
    }
    sheet.set(&json!({"windows.0.x":0.501,"windows.0.y":0.25,"windows.-":{"app":"photo_viewer","picture":"b.jpg","width":0.35,"z":8,"overlapWith":[0]}})).unwrap();
    assert_eq!(sheet.media(true).unwrap()["windows.1.picture"], "b.jpg");
    let out = sheet.compile().unwrap();
    assert!(out[PAGE].contains("slot: index"));
    assert!(out[PAGE].contains("includes(q.spec.slot)"));
    let mut second = Sheet::open(out).unwrap();
    second.set(&json!({"windows.1.y":0.61})).unwrap();
    assert_eq!(
        second.compile().unwrap()[PAGE]
            .matches("intentional window overlaps")
            .count(),
        1
    );
}
