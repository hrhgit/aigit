use super::*;
use crate::git::{Ident, StepCommit};

fn sc(id: &str, parents: &[&str], msg: &str) -> StepCommit {
    StepCommit {
        id: id.to_string(),
        parents: parents.iter().map(|s| s.to_string()).collect(),
        author: Ident::default(),
        message: msg.to_string(),
    }
}

fn land_msg(ch: &str, ver: &str) -> String {
    format!("land\n\nAigit-Change: {ch}\nAigit-Version: {ver}\n")
}

fn rev_msg(target: &str) -> String {
    format!("rev\n\nAigit-Revert: {target}\n")
}

#[test]
fn k01_and_k05_parent_swap_invariance_in_pure_state_machine() {
    let ch = "11111111";
    let ver = "vvvvvvvv";
    let known: HashSet<(String, String)> = [(ver.into(), ch.into())].into_iter().collect();

    // K-01: L_old in step 1; step 2 has parallel L_new + R_old(L_old) in both orders.
    let b1 = StepBatch {
        tip_id: "l_old".into(),
        first_parent: None,
        commits: vec![sc("l_old", &[], &land_msg(ch, ver))],
    };
    for swap in [false, true] {
        let mut st = TrunkState {
            rows: BTreeMap::new(),
            known_versions: known.clone(),
        };
        st.apply_batch(&b1, 1).unwrap();
        let s_parents = if swap {
            ["r_old", "l_new"]
        } else {
            ["l_new", "r_old"]
        };
        let b2 = StepBatch {
            tip_id: "m".into(),
            first_parent: Some("l_old".into()),
            commits: vec![
                sc("l_new", &["l_old"], &land_msg(ch, ver)),
                sc("r_old", &["l_old"], &rev_msg("l_old")),
                sc("s", &s_parents, "s"),
                sc("m", &["l_old", "s"], "m"),
            ],
        };
        st.apply_batch(&b2, 2).unwrap();
        assert_eq!(st.live_spell(ch, ver).unwrap().as_deref(), Some("l_new"));
        assert_eq!(st.rows["l_old"].spell_reverted_by.as_deref(), Some("r_old"));
        assert_eq!(st.rows["l_new"].spell_reverted_by, None);
    }

    // K-05: R1(L_old) parallel with L_new -> R2(L_old), swapped parents -> always NOT live.
    for swap in [false, true] {
        let mut st = TrunkState {
            rows: BTreeMap::new(),
            known_versions: known.clone(),
        };
        st.apply_batch(&b1, 1).unwrap();
        let s_parents = if swap { ["r2", "r1"] } else { ["r1", "r2"] };
        let b2 = StepBatch {
            tip_id: "m".into(),
            first_parent: Some("l_old".into()),
            commits: vec![
                sc("r1", &["l_old"], &rev_msg("l_old")),
                sc("l_new", &["l_old"], &land_msg(ch, ver)),
                sc("r2", &["l_new"], &rev_msg("l_old")),
                sc("s", &s_parents, "s"),
                sc("m", &["l_old", "s"], "m"),
            ],
        };
        st.apply_batch(&b2, 2).unwrap();
        assert_eq!(st.live_spell(ch, ver).unwrap(), None);
        assert_eq!(st.rows["l_old"].reverted_by.as_deref(), Some("r1"));
    }
}
