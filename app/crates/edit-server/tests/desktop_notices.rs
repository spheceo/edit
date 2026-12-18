use edit_server::window::{Asking, Notice, Window};
use std::time::Duration;

#[tokio::test]
async fn reset_and_language_notices_reach_the_native_window_and_badge() {
    let window = Window::default();
    window.set_hold(Duration::ZERO);
    window.next(Asking::default(), "build").await;

    for (index, (key, title, path)) in [
        ("reset:one:1", "The agent needs you", "/p/one"),
        ("language:two:fr", "French is ready", "/p/two"),
    ]
    .into_iter()
    .enumerate()
    {
        let notice = Notice {
            key: key.into(),
            title: title.into(),
            body: "Ready for your attention".into(),
            path: path.into(),
        };
        assert!(window.notify(notice.clone()));
        let asking = Asking {
            badge: Some(index as u64),
            ..Asking::default()
        };
        let answer = window.next(asking, "build").await;
        assert_eq!(answer.notices, [notice]);
        assert_eq!(answer.badge, Some(index as u64 + 1));
    }
}
