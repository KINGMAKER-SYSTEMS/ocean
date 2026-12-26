use std::fs::{self, File};

use super::*;
use crate::github::checks::Checks;

/// It had printed more than one look reads.
#[tokio::test]
async fn all_that_an_ended_job_has_printed_is_searched() {
    let temp = tempfile::tempdir().unwrap();
    const FIRST: u64 = 64 * 1024 * 1024;
    File::create(temp.path().join("out"))
        .and_then(|out| out.set_len(FIRST))
        .unwrap();
    fs::write(temp.path().join(format!("out-{FIRST}")), "\nneedle\n").unwrap();
    let folder = Folder::at(temp.path().to_owned());
    for (pattern, is_there) in [("^needle$", true), ("^thread$", false)] {
        let args = json!({"what": "line", "target": 1, "pattern": pattern});
        let wait = Wait::parse(&args, temp.path()).unwrap();
        let searched = serde_json::from_value(json!([{"to": 0, "known": null}])).unwrap();
        let checks = Arc::new(Checks::of("gh"));
        let look = Look::new(&wait, Some(folder.clone()), searched, &checks).unwrap();
        let job = Awaited {
            id: RequestId::new_v4(),
            folder: folder.clone(),
            ended: None,
        };
        let until = Utc::now().timestamp_millis() + 60_000;
        match outcome(look, wait.what, Some(job), until).await {
            Outcome::Seen(seen) => assert!(is_there && seen.more == "needle", "{seen:?}"),
            Outcome::JobEnded => assert!(!is_there),
            Outcome::TimeIsOver(why) => panic!("{why}"),
        }
    }
}
