use std::time::{Duration, Instant};

use bevy::prelude::*;
use typst::layout::{Frame, FrameItem};

/// Updates `app` until `done` returns true, since asynchronous
/// compiles can take several updates to finish. Panics after ten
/// seconds.
pub fn update_until(
    app: &mut App,
    mut done: impl FnMut(&mut App) -> bool,
) {
    let start = Instant::now();
    loop {
        app.update();
        if done(app) {
            return;
        }
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "still not done after ten seconds"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// The text in `frame`, including nested groups.
pub fn text_of(frame: &Frame) -> String {
    frame
        .items()
        .map(|(_, item)| match item {
            FrameItem::Text(text) => text.text.to_string(),
            FrameItem::Group(group) => text_of(&group.frame),
            _ => String::new(),
        })
        .collect()
}
