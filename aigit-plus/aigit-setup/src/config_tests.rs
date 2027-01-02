use super::*;

fn resolve(
    saved: &SavedConfig,
    role: Option<Role>,
    filters: FilterArgs<'_>,
) -> Result<ResolvedConfig> {
    resolve_available(saved, role, filters, &Plugin::ALL)
}

#[test]
fn role_defaults_match_design() {
    assert_eq!(
        Role::Local.default_plugins(),
        vec![
            Plugin::Agent,
            Plugin::Run,
            Plugin::Autoland,
            Plugin::Notice,
            Plugin::Delivery,
            Plugin::Who,
            Plugin::Crosscheck,
            Plugin::Bigfile,
            Plugin::Card,
            Plugin::Mergedriver,
            Plugin::Test,
            Plugin::Issue,
            Plugin::Sample,
            Plugin::Dispatch,
            Plugin::Fix,
            Plugin::Line,
            Plugin::Files,
            Plugin::Keep,
            Plugin::Disk,
            Plugin::Web,
            Plugin::Daemon,
            Plugin::Park,
        ]
    );
}

#[test]
fn resolve_preserves_saved_and_updates_filters() {
    let saved = SavedConfig {
        role: Some(Role::Local),
        only: None,
        skip: Some(vec![Plugin::Bigfile]),
        managed: vec![
            Plugin::Agent,
            Plugin::Run,
            Plugin::Autoland,
            Plugin::Notice,
            Plugin::Delivery,
            Plugin::Who,
            Plugin::Crosscheck,
            Plugin::Card,
            Plugin::Mergedriver,
            Plugin::Test,
            Plugin::Issue,
            Plugin::Sample,
            Plugin::Dispatch,
            Plugin::Fix,
            Plugin::Line,
            Plugin::Files,
            Plugin::Keep,
            Plugin::Disk,
            Plugin::Web,
            Plugin::Daemon,
            Plugin::Park,
        ],
        repo: None,
    };
    let rerun = resolve(&saved, None, FilterArgs::default()).unwrap();
    assert_eq!(rerun.role, Role::Local);
    assert_eq!(rerun.skip, Some(vec![Plugin::Bigfile]));
    assert!(!rerun.plugins.contains(&Plugin::Bigfile));
    assert!(!rerun.config_changed);

    let restored = resolve(
        &saved,
        None,
        FilterArgs {
            no_skip: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(restored.skip, None);
    assert!(restored.plugins.contains(&Plugin::Bigfile));
    assert!(restored.config_changed);

    let only_args = ["agent".into(), "web".into()];
    let narrowed = resolve(
        &saved,
        None,
        FilterArgs {
            only: Some(&only_args),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(narrowed.role, Role::Local);
    assert_eq!(narrowed.skip, None);
    assert_eq!(narrowed.plugins, vec![Plugin::Agent, Plugin::Web]);
    assert!(narrowed.stale_plugins.contains(&Plugin::Test));
    assert!(narrowed.config_changed);

    let saved_only = SavedConfig {
        role: Some(Role::Local),
        only: Some(vec![Plugin::Agent]),
        skip: None,
        managed: vec![Plugin::Agent],
        repo: None,
    };
    let cleared_only = resolve(
        &saved_only,
        None,
        FilterArgs {
            no_only: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(cleared_only.only, None);
    assert_eq!(cleared_only.plugins, Role::Local.default_plugins());
    assert!(cleared_only.config_changed);
}

#[test]
fn rejects_disabled_roles_upstream_and_unknown_plugin() {
    let saved = SavedConfig::default();
    for role in [Role::Client, Role::Server] {
        let err_role = resolve(&saved, Some(role), FilterArgs::default()).unwrap_err();
        assert_eq!(err_role.code, "disabled");
        assert!(err_role.message.contains("--remote"));

        let saved_role = SavedConfig {
            role: Some(role),
            ..Default::default()
        };
        let err_saved = resolve(&saved_role, None, FilterArgs::default()).unwrap_err();
        assert_eq!(err_saved.code, "disabled");
        assert!(err_saved.message.contains("--remote"));
    }

    let up = ["upstream".into()];
    let err_only = resolve(
        &saved,
        None,
        FilterArgs {
            only: Some(&up),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert_eq!(err_only.code, "disabled");
    assert!(err_only.message.contains("--remote"));

    let err_skip = resolve(
        &saved,
        None,
        FilterArgs {
            skip: Some(&up),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert_eq!(err_skip.code, "disabled");
    assert!(err_skip.message.contains("--remote"));

    let multi = ["multi".into()];
    let err_multi = resolve(
        &saved,
        None,
        FilterArgs {
            only: Some(&multi),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert_eq!(err_multi.code, "usage");
    assert!(err_multi.message.contains("--remote"));

    let bogus = ["bogus".into()];
    let err_unknown = resolve(
        &saved,
        None,
        FilterArgs {
            only: Some(&bogus),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert_eq!(err_unknown.code, "usage");
}

#[test]
fn the_repository_list_wins_and_machine_only_plugins_stay() {
    let saved = SavedConfig {
        role: Some(Role::Local),
        skip: Some(vec![Plugin::Test]),
        managed: vec![Plugin::Agent, Plugin::Card, Plugin::Bigfile, Plugin::Web],
        repo: Some(RepoPlugins {
            wanted: vec![Plugin::Agent, Plugin::Test],
            extra: vec![Plugin::Card],
            missing: vec!["bigfile".into()],
            governed: ["agent", "test", "card", "bigfile"]
                .map(String::from)
                .to_vec(),
        }),
        ..Default::default()
    };
    let got = resolve(&saved, None, FilterArgs::default()).unwrap();
    assert_eq!(got.plugins, [Plugin::Agent, Plugin::Test, Plugin::Web]);
    assert_eq!(got.stale_plugins, [Plugin::Card]);
    assert_eq!(got.missing, ["bigfile"]);
    assert!(got.skip.is_none() && got.config_changed);
    let only = ["agent".into()];
    let filters = FilterArgs {
        only: Some(&only),
        ..Default::default()
    };
    assert_eq!(resolve(&saved, None, filters).unwrap_err().code, "managed");
}
