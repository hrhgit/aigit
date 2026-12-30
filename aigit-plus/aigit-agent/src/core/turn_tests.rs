use super::*;

#[test]
fn decision_table_lead_dispositions_and_local_bg() {
    // Host unknown (`None`) with confirmed local bg in subtree: keep bg holds, unconfirmed idle
    // (it lands although the task is still open: no later turn end is promised).
    let lead_bg = decide_turn(TurnInput {
        is_lead: true,
        disposition: TurnDisposition::Unverified,
        host_bg: None,
        background_cwd_unknown: false,
        subtree_bg: true,
    });
    assert_eq!(
        lead_bg,
        TurnPlan {
            holds: HoldAction::ReleaseSubtreeNonConfirmedBg,
            land: true,
            can_continue: true,
            bg_running: true,
            idle: IdleMark::Idle { confirmed: false },
        }
    );

    // Lead Complete: land, release subtree, can continue, confirmed idle.
    assert_eq!(
        decide_turn(TurnInput {
            is_lead: true,
            disposition: TurnDisposition::Complete,
            host_bg: Some(false),
            background_cwd_unknown: false,
            subtree_bg: false,
        }),
        TurnPlan {
            holds: HoldAction::ReleaseSubtreeAll,
            land: true,
            can_continue: true,
            bg_running: false,
            idle: IdleMark::Idle { confirmed: true },
        }
    );

    // Lead Unverified without bg: still lands, unconfirmed idle.
    assert_eq!(
        decide_turn(TurnInput {
            is_lead: true,
            disposition: TurnDisposition::Unverified,
            host_bg: None,
            background_cwd_unknown: false,
            subtree_bg: false,
        }),
        TurnPlan {
            holds: HoldAction::ReleaseSubtreeNonConfirmedBg,
            land: true,
            can_continue: true,
            bg_running: false,
            idle: IdleMark::Idle { confirmed: false },
        }
    );

    // Lead Failed: still lands, never continues, stays busy.
    assert_eq!(
        decide_turn(TurnInput {
            is_lead: true,
            disposition: TurnDisposition::Failed,
            host_bg: Some(false),
            background_cwd_unknown: false,
            subtree_bg: false,
        }),
        TurnPlan {
            holds: HoldAction::ReleaseSubtreeAll,
            land: true,
            can_continue: false,
            bg_running: false,
            idle: IdleMark::Busy,
        }
    );

    // Lead WaitingBackground: confirms bg holds, but the model itself has stopped:
    // it takes todos and is idle, unconfirmed (it lands although the task is still open).
    assert_eq!(
        decide_turn(TurnInput {
            is_lead: true,
            disposition: TurnDisposition::WaitingBackground,
            host_bg: Some(true),
            background_cwd_unknown: false,
            subtree_bg: false,
        }),
        TurnPlan {
            holds: HoldAction::ConfirmBackground,
            land: true,
            can_continue: true,
            bg_running: true,
            idle: IdleMark::Idle { confirmed: false },
        }
    );
}

#[test]
fn decision_table_helper_and_host_bg_release_rules() {
    // Host says no background (`Some(false)`): ALWAYS release actor + descendants.
    for (is_lead, disposition, subtree_bg) in [
        (true, TurnDisposition::Complete, true),
        (true, TurnDisposition::Unverified, true),
        (true, TurnDisposition::Failed, true),
        (false, TurnDisposition::Complete, true),
        (false, TurnDisposition::Unverified, true),
        (false, TurnDisposition::Failed, true),
    ] {
        let p = decide_turn(TurnInput {
            is_lead,
            disposition,
            host_bg: Some(false),
            background_cwd_unknown: false,
            subtree_bg,
        });
        assert_eq!(p.holds, HoldAction::ReleaseSubtreeAll);
    }

    // Helper with local bg: never marks the main session idle; `finish_helper` holds its todos.
    assert_eq!(
        decide_turn(TurnInput {
            is_lead: false,
            disposition: TurnDisposition::Unverified,
            host_bg: None,
            background_cwd_unknown: false,
            subtree_bg: true,
        }),
        TurnPlan {
            holds: HoldAction::ReleaseSubtreeNonConfirmedBg,
            land: false,
            can_continue: true,
            bg_running: true,
            idle: IdleMark::Busy,
        }
    );

    // Helper Complete: never lands, stays busy, can continue to hand over own todos.
    assert_eq!(
        decide_turn(TurnInput {
            is_lead: false,
            disposition: TurnDisposition::Complete,
            host_bg: Some(false),
            background_cwd_unknown: false,
            subtree_bg: false,
        }),
        TurnPlan {
            holds: HoldAction::ReleaseSubtreeAll,
            land: false,
            can_continue: true,
            bg_running: false,
            idle: IdleMark::Busy,
        }
    );
}
