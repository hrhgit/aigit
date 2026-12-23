//! Deterministic split-todo lifecycle regression for B22.

mod common;

use common::{Lab, lines};

const SPLIT: &str = "aigit-bigfile:split:src/big.rs";

fn is_clear(call: &[String]) -> bool {
    call.iter().any(|arg| arg == "--clear")
}

#[test]
fn split_todo_survives_other_workdir_changes_until_file_is_under_limit() {
    let lab = Lab::new("split-todo-lifecycle");
    lab.mock_agent();
    lab.config("aigit-bigfile.warnLines", "5");
    lab.config("aigit-bigfile.maxLines", "10");

    let first = lab.connect("first");
    lab.publish(&first, "src/big.rs", &lines("base", 5));
    lab.land(&first);

    // Crossing the limit on landing sends a split todo. Closing the change
    // leaves that todo active until the file itself is small enough.
    lab.publish(&first, "src/big.rs", &lines("large", 12));
    lab.land(&first);
    let calls = lab.tells(SPLIT);
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert!(calls[0].iter().any(|arg| arg == "--todo"), "{calls:?}");
    assert!(!is_clear(&calls[0]), "{calls:?}");

    // A second workdir inherits the oversized main and may keep it oversized.
    // That change must not take back the still-valid split todo.
    let second = lab.connect("second");
    lab.publish(&second, "src/big.rs", &lines("still-large", 11));
    let calls = lab.tells(SPLIT);
    assert_eq!(calls.len(), 1, "still over limit: {calls:?}");
    assert!(!is_clear(&calls[0]), "still over limit: {calls:?}");

    // Shrinking from the second workdir clears the original todo.
    lab.publish(&second, "src/big.rs", &lines("small", 8));
    let calls = lab.tells(SPLIT);
    assert_eq!(calls.len(), 2, "{calls:?}");
    assert!(!is_clear(&calls[0]), "original todo: {calls:?}");
    assert!(is_clear(&calls[1]), "shrink must clear: {calls:?}");
}
