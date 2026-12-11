use std::fs;
use std::path::PathBuf;

use nix::mount::MsFlags;

use crate::internal::alpm::{Alpm, Error as AlpmWrapError, PackageFrom};
use crate::internal::commands::ShellCommand;
use crate::internal::dependencies::{Condition, Dependency, DependencyInformation};
use crate::internal::mount::ChrootMounts;
use crate::internal::rpc::{
    info, rpcinfo, rpcinfo_many, rpcsearch, search, suggest, suggest_pkgbase,
    PackageInfo, PackageInfoRaw, PackageMetadata, RPCError, SearchField,
};
use crate::internal::structs::Options;
use crate::internal::{detect, is_tty, prompt_sudo_single, sort, start_sudoloop, utils, uwu_enabled};
use crate::test::helpers::{
    lock_env, run_subprocess_test, start_mock_http_server, MockBin,
};
use crate::uwu;

#[test]
fn test_uwu_and_is_tty() {
    if std::env::var("EPSILON_TEST_SUBPROCESS").as_deref() == Ok("uwu_extra") {
        let _g = lock_env();
        assert!(uwu_enabled());
        return;
    }

    let _g = lock_env();
    assert_eq!(uwu!("hello World nature Name NA"), "hewwo Wowwd nyatuwe Nyame NYA");
    let _ = is_tty();
    let _ = uwu_enabled();

    let tmp_cfg = crate::test::helpers::unique_temp_dir("uwu_cfg");
    fs::create_dir_all(tmp_cfg.join("epsi")).unwrap();
    fs::write(
        tmp_cfg.join("epsi/config.toml"),
        "[base]\npacdiff_warn = true\naur_verification_prompt = true\n[extra]\nuwu = true\n[bin]\nsudo = \"sudo\"\n",
    )
    .unwrap();
    let out = run_subprocess_test(
        "test::internal_tests::test_uwu_and_is_tty",
        &[
            ("EPSILON_TEST_SUBPROCESS", "uwu_extra"),
            ("XDG_CONFIG_HOME", tmp_cfg.to_str().unwrap()),
        ],
    );
    assert!(out.status.success());
    crate::test::helpers::cleanup_dir(&tmp_cfg);
}

#[test]
fn test_utils_dirs_wrap_and_root() {
    let _g = lock_env();
    let cfg_dir = utils::get_config_dir();
    let cache_dir = utils::get_cache_dir();
    assert!(cfg_dir.exists());
    assert!(cache_dir.exists());
    assert!(!utils::is_run_with_root());

    // wrap_text calls crossterm::terminal::size(), which may fail without a TTY,
    // so only call it when terminal::size() is available, or test in a PTY if needed.
    if crossterm::terminal::size().is_ok() {
        let wrapped = utils::wrap_text("hello world this is a long line", 2);
        assert!(!wrapped.is_empty());
    }
}

#[test]
fn test_escalate_with_args_subprocess() {
    if std::env::var("EPSILON_TEST_SUBPROCESS").as_deref() == Ok("escalate") {
        utils::escalate_with_args(&["--extra"], true);
        return;
    }
    if std::env::var("EPSILON_TEST_SUBPROCESS").as_deref() == Ok("escalate_nopres") {
        utils::escalate_with_args(&[], false);
        return;
    }

    let _guard = lock_env();
    let mock = MockBin::new("escalate_bin");
    // sudo mock exits with 42 so we know escalate_with_args invoked sudo ...
    mock.add_script("sudo", "#!/bin/sh\nexit 42\n");

    let out = run_subprocess_test(
        "test::internal_tests::test_escalate_with_args_subprocess",
        &[
            ("EPSILON_TEST_SUBPROCESS", "escalate"),
            ("PATH", &mock.path_str()),
        ],
    );
    assert_eq!(out.status.code(), Some(42));

    let out2 = run_subprocess_test(
        "test::internal_tests::test_escalate_with_args_subprocess",
        &[
            ("EPSILON_TEST_SUBPROCESS", "escalate_nopres"),
            ("PATH", &mock.path_str()),
        ],
    );
    assert_eq!(out2.status.code(), Some(42));
}

#[tokio::test]
async fn test_shell_command_variants() {
    let _guard = lock_env();
    let mock = MockBin::new("shell_cmd");

    mock.add_script("checkupdates", "#!/bin/sh\necho \"pkg 1.0 -> 2.0\"\nexit 0\n");
    mock.add_script("bash", "#!/bin/sh\nexit 0\n");
    mock.add_script("false_cmd", "#!/bin/sh\nexit 1\n");

    let out = ShellCommand::checkupdates().wait_with_output().await.unwrap();
    assert!(out.stdout.contains("pkg 1.0 -> 2.0"));

    ShellCommand::bash().arg("-c").arg("true").wait_success().await.unwrap();
    ShellCommand::sudo().arg("-V").wait().await.unwrap_or_else(|_| std::process::ExitStatus::default());

    let err = ShellCommand::pacman().arg("--fail").wait_success().await;
    // Note: if real pacman is in PATH and not mocked, or if we mock pacman:
    mock.add_script("pacman", "#!/bin/sh\nexit 1\n");
    let err2 = ShellCommand::pacman().wait_success().await;
    assert!(err2.is_err());
    let _ = err;
}

#[tokio::test]
async fn test_sudoloop_and_detect_no_pacnew() {
    let _guard = lock_env();
    let mock = MockBin::new("sudoloop_detect");
    mock.add_script("sudo", "#!/bin/sh\nexit 0\n");
    mock.add_script("pacdiff", "#!/bin/sh\nexit 0\n");

    prompt_sudo_single().await.unwrap();
    start_sudoloop().await;

    // With empty pacdiff output, detect() finishes without prompting
    detect().await;
}

#[test]
fn test_mount_chroot_mounts() {
    let mut mounts = ChrootMounts::new();
    mounts
        .maybe_add_mount(false, Some("proc"), "/tmp/proc", Some("proc"), MsFlags::empty(), None)
        .unwrap();
    mounts
        .maybe_add_mount(true, Some("proc"), "/tmp/proc_ok", Some("proc"), MsFlags::empty(), None)
        .unwrap();
    let err = mounts.add_mount(
        Some("proc"),
        "/tmp/fail_mount",
        Some("proc"),
        MsFlags::empty(),
        None,
    );
    assert!(err.is_err());
    drop(mounts);
}

#[test]
fn test_alpm_wrapper() {
    let err1: AlpmWrapError = alpm::Error::PkgNotFound.into();
    assert!(!err1.to_string().is_empty());
    let pconf_err = pacmanconf::Config::from_file(std::path::Path::new("/nonexistent_pacman_conf_xyz")).unwrap_err();
    let err2: AlpmWrapError = pconf_err.into();
    assert!(!err2.to_string().is_empty());

    if let Ok(alpm) = Alpm::new() {
        let _h = alpm.handler();
        if let Ok(pkg) = alpm.load(PackageFrom::LocalDb("bash".into())) {
            assert_eq!(pkg.name(), "bash");
        }
        if let Ok(pkg) = alpm.load(PackageFrom::SyncDb("bash".into())) {
            assert_eq!(pkg.name(), "bash");
        }
        assert!(alpm.load(PackageFrom::SyncDb("nonexistent_pkg_xyz_12345".into())).is_err());
        assert!(alpm.load(PackageFrom::File(PathBuf::from("/tmp/does_not_exist.pkg.tar.zst"))).is_err());
        let _ = alpm.group_packages("lv2-plugins".into());
        assert!(alpm.group_packages("nonexistent_group_xyz_12345".into()).is_err());
    }
}

#[tokio::test]
async fn test_rpc_all_endpoints_and_serialization() {
    let _guard = lock_env();

    // Test SearchField variants
    let fields = [
        SearchField::Name,
        SearchField::NameDesc,
        SearchField::Maintainer,
        SearchField::Depends,
        SearchField::MakeDepends,
        SearchField::OptDepends,
        SearchField::CheckDepends,
        SearchField::Submitter,
        SearchField::Provides,
        SearchField::Conflicts,
        SearchField::Replaces,
        SearchField::Keywords,
        SearchField::Groups,
        SearchField::CoMaintainers,
    ];
    for f in fields {
        assert!(!f.as_str().is_empty());
        assert_eq!(f.to_string(), f.as_str());
        assert!(!format!("{f:?}").is_empty());
    }

    // Test deserialize_optional_u64 variants (JSON + YAML for visit_some/visit_i64)
    let yaml_meta: PackageMetadata = serde_yaml::from_str("Name: y\nOutOfDate: -5\n").unwrap();
    assert!(yaml_meta.out_of_date.is_none());
    let yaml_meta2: PackageMetadata = serde_yaml::from_str("Name: y2\nOutOfDate: 789\n").unwrap();
    assert_eq!(yaml_meta2.out_of_date, Some(789));
    let json_samples = [
        r#"{"Name":"a","OutOfDate":null}"#,
        r#"{"Name":"b","OutOfDate":123}"#,
        r#"{"Name":"c","OutOfDate":-1}"#,
        r#"{"Name":"d","OutOfDate":""}"#,
        r#"{"Name":"e","OutOfDate":"456"}"#,
    ];
    for (idx, s) in json_samples.iter().enumerate() {
        let meta: PackageMetadata = serde_json::from_str(s).unwrap();
        match idx {
            0 | 2 | 3 => assert!(meta.out_of_date.is_none()),
            1 => assert_eq!(meta.out_of_date, Some(123)),
            4 => assert_eq!(meta.out_of_date, Some(456)),
            _ => unreachable!(),
        }
    }
    assert!(serde_json::from_str::<PackageMetadata>(r#"{"Name":"f","OutOfDate":"notanumber"}"#).is_err());

    // Roundtrip PackageInfo <-> PackageInfoRaw
    let raw: PackageInfoRaw = serde_json::from_str(r#"{"Name":"yay","Version":"12.0","Depends":["git"]}"#).unwrap();
    let pkg_info: PackageInfo = raw.into();
    let back_raw: PackageInfoRaw = pkg_info.into();
    assert_eq!(back_raw.name, "yay");

    // Start local mock AUR server
    let (url, handle) = start_mock_http_server(|req| {
        let first_line = req.lines().next().unwrap_or("");
        if first_line.contains("/rpc/v5/info/err_json") {
            ("400 Bad Request".into(), r#"{"error":"bad query"}"#.into())
        } else if first_line.contains("/rpc/v5/info/err_empty_json") {
            ("400 Bad Request".into(), r#"{}"#.into())
        } else if first_line.contains("/rpc/v5/info/err_http") {
            ("500 Internal Server Error".into(), "plain error".into())
        } else if first_line.contains("/rpc/v5/info/aur_err") {
            ("200 OK".into(), r#"{"version":5,"type":"error","resultcount":0,"results":[],"error":"rate limit"}"#.into())
        } else if first_line.contains("/rpc/v5/info") {
            (
                "200 OK".into(),
                r#"{"version":5,"type":"multiinfo","resultcount":1,"results":[{"Name":"yay","Version":"12.0","PackageBase":"yay","Depends":["git"],"MakeDepends":["go"],"CheckDepends":[]}]}"#.into(),
            )
        } else if first_line.contains("/rpc/v5/search") {
            (
                "200 OK".into(),
                r#"{"version":5,"type":"search","resultcount":1,"results":[{"Name":"yay","Version":"12.0"}]}"#.into(),
            )
        } else if first_line.contains("/rpc/v5/suggest-pkgbase") {
            ("200 OK".into(), r#"["yay-base"]"#.into())
        } else if first_line.contains("/rpc/v5/suggest") {
            ("200 OK".into(), r#"["yay"]"#.into())
        } else {
            ("404 Not Found".into(), "{}".into())
        }
    })
    .await;

    std::env::set_var("EPSILON_TEST_AUR_URL", &url);

    // Empty inputs
    assert!(info::<Vec<String>, String>(vec![]).await.unwrap().is_empty());
    assert!(search("   ").await.unwrap().is_empty());
    assert!(suggest("  ").await.unwrap().is_empty());
    assert!(suggest_pkgbase("  ").await.unwrap().is_empty());

    // Single info, multi info (<=200), chunked info (>200)
    let one = rpcinfo("yay").await.unwrap();
    assert_eq!(one.unwrap().metadata.name, "yay");

    let many = rpcinfo_many(&["yay".into(), "paru".into()]).await.unwrap();
    assert!(!many.is_empty());

    let over_200: Vec<String> = (0..205).map(|i| format!("pkg{i}")).collect();
    let chunked = info(&over_200).await.unwrap();
    assert_eq!(chunked.len(), 2);

    // Error branches
    let http_err = info(["err_http"]).await.unwrap_err();
    assert!(matches!(http_err, RPCError::HTTP(_)));
    assert!(!http_err.to_string().is_empty());
    assert!(!format!("{http_err:?}").is_empty());
    assert!(matches!(info(["err_empty_json"]).await, Err(RPCError::HTTP(_))));
    assert!(matches!(info(["err_json"]).await, Err(RPCError::RPC(_))));
    assert!(matches!(info(["aur_err"]).await, Err(RPCError::RPC(_))));

    // Search & suggest
    let sr = rpcsearch("yay".into(), None).await.unwrap();
    assert_eq!(sr.len(), 1);
    let sr_by = rpcsearch("yay".into(), Some(SearchField::Maintainer)).await.unwrap();
    assert_eq!(sr_by.len(), 1);

    assert_eq!(suggest("ya").await.unwrap(), vec!["yay"]);
    assert_eq!(suggest_pkgbase("ya").await.unwrap(), vec!["yay-base"]);

    std::env::remove_var("EPSILON_TEST_AUR_URL");
    handle.abort();
}

#[tokio::test]
async fn test_dependencies_and_sort() {
    let _guard = lock_env();

    // Condition parsing
    assert!(matches!(Condition::try_from_str("="), Some(Condition::Eq)));
    assert!(matches!(Condition::try_from_str("<="), Some(Condition::Le)));
    assert!(matches!(Condition::try_from_str(">="), Some(Condition::Ge)));
    assert!(matches!(Condition::try_from_str(">"), Some(Condition::Gt)));
    assert!(matches!(Condition::try_from_str("<"), Some(Condition::Lt)));
    assert!(Condition::try_from_str("!=").is_none());

    let d1 = Dependency::try_from_str("foo>=1.2.3").unwrap();
    assert_eq!(d1.name, "foo");
    assert_eq!(d1.version.as_deref(), Some("1.2.3"));
    assert!(Dependency::try_from_str("!!!invalid").is_none());

    let mock = MockBin::new("deps_sort");
    // Mock pacman: -Q returns empty (unfulfilled) except for "already-installed",
    // -Ss returns 0 (found in repo) for "repo-dep" and "repo-makedep"
    mock.add_script(
        "pacman",
        "#!/bin/sh\nif [ \"$1\" = \"-Q\" ]; then\n  case \"$*\" in\n    *already-installed*) echo \"already-installed 1.0\"; exit 0;;\n    *) exit 0;;\n  esac\nfi\nif [ \"$1\" = \"-Ss\" ]; then\n  case \"$2\" in\n    repo-dep|repo-makedep) exit 0;;\n    *) exit 1;;\n  esac\nfi\nexit 0\n",
    );

    let (url, handle) = start_mock_http_server(|req| {
        if req.contains("/rpc/v5/info") && req.contains("rpc-fail") {
            ("500 Internal Server Error".into(), "fail".into())
        } else if req.contains("/rpc/v5/info") {
            (
                "200 OK".into(),
                r#"{"version":5,"type":"multiinfo","resultcount":1,"results":[{"Name":"aur-dep","Version":"1.0","PackageBase":"aur-dep","Depends":["repo-dep"],"MakeDepends":["repo-makedep"],"CheckDepends":["repo-checkdep"]}]}"#.into(),
            )
        } else {
            ("200 OK".into(), r#"{"version":5,"type":"multiinfo","resultcount":0,"results":[]}"#.into())
        }
    })
    .await;
    std::env::set_var("EPSILON_TEST_AUR_URL", &url);

    let root_pkg: PackageInfo = serde_json::from_str::<PackageInfoRaw>(
        r#"{"Name":"my-aur-pkg","Version":"1.0","Depends":["aur-dep","already-installed"],"MakeDepends":["aur-dep","repo-makedep"],"CheckDepends":["aur-dep","missing-check-dep"]}"#,
    )
    .unwrap()
    .into();

    let dep_info = DependencyInformation::for_package(&root_pkg).await.unwrap();
    assert!(dep_info.depends().contains("aur-dep"));
    assert!(dep_info.make_depends().contains("repo-makedep"));
    assert!(!dep_info.all_aur_depends().is_empty());
    assert!(!dep_info.all_repo_depends().is_empty());

    // Test RPC error mapping in resolve_check_depends and resolve_make_depends
    let fail_check: PackageInfo = serde_json::from_str::<PackageInfoRaw>(
        r#"{"Name":"p1","Version":"1.0","CheckDepends":["rpc-fail"]}"#,
    )
    .unwrap()
    .into();
    assert!(DependencyInformation::for_package(&fail_check).await.is_err());

    let fail_make: PackageInfo = serde_json::from_str::<PackageInfoRaw>(
        r#"{"Name":"p2","Version":"1.0","MakeDepends":["rpc-fail"]}"#,
    )
    .unwrap()
    .into();
    assert!(DependencyInformation::for_package(&fail_make).await.is_err());

    // Also test sort() including a group ("base-devel")
    let opts = Options {
        noconfirm: true,
        quiet: true,
        asdeps: false,
        upgrade: false,
        needed: false,
    };
    let sorted = sort(&["bash".into(), "lv2-plugins".into(), "aur-dep".into(), "nonexistent_xyz_999".into()], opts).await;
    assert!(sorted.repo.contains(&"bash".to_string()));
    assert!(sorted.nf.contains(&"nonexistent_xyz_999".to_string()));

    std::env::remove_var("EPSILON_TEST_AUR_URL");
    handle.abort();
}
