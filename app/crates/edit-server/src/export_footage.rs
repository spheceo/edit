//! Exports use the same missing-file checks and waiver as the editor.

pub use crate::missing_media::{held, playable};

#[cfg(test)]
mod tests {
    use super::*;
    use edit_core::Project;
    use serde_json::json;

    #[test]
    fn footage_not_here_holds_the_export_until_it_is_gone_on_without() {
        let home = tempfile::tempdir().unwrap();
        let project: Project = serde_json::from_value(json!({
            "version": 1, "id": "p", "name": "P", "settings": {"width": 320, "height": 180, "fps": 30},
            "tracks": [{"id": "v1", "kind": "video", "name": "V1"}],
            "media": [{"id": "m1", "name": "CH03.avi", "path": "/nowhere/CH03.avi", "kind": "video",
                       "duration": 10.0, "width": 320, "height": 180, "fps": 30.0, "has_audio": false}],
            "clips": [{"id": "c1", "track": "v1", "start": 0, "duration": 30, "type": "video",
                       "media": "m1", "source_in": 0.0}]
        }))
        .unwrap();
        assert_eq!(
            held(home.path(), &project).as_deref(),
            Some("The export waits: 1 file didn't come in: CH03.avi. Retry it at the cloud in the top bar, or go on without it there.")
        );
        std::fs::write(
            home.path().join("footage-gone-without.json"),
            r#"{"p": ["m1"]}"#,
        )
        .unwrap();
        assert_eq!(held(home.path(), &project), None);
        let read = playable(home.path(), &project);
        assert_eq!(read.clips.len(), 1);
        assert!(read.clips[0].media_id().is_none());
    }
}
