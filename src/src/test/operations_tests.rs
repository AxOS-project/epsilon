use std::fs;
use std::path::PathBuf;
use std::str::FromStr;

use crate::args::{ManifestGenerateArgs, StrapArgs, UpgradeArgs};
use crate::internal::exit_code::AppExitCode;
use crate::internal::rpc::{PackageInfo, PackageInfoRaw, SearchField};
use crate::internal::structs::Options;
use crate::logging::Printable;
use crate::operations::common::create_dependency_batches;
use crate::operations::{
    aur_install, aur_search, clean, generate_manifest, install, interpret_manifest,
    search as repo_search, strap, sync, uninstall, upgrade, BuildContext, BuildPath, BuildStep,
    SearchBy,
};
use crate::test::helpers::{
    cleanup_dir, lock_env, run_pty_subprocess_test, run_subprocess_test, start_mock_http_server,
    unique_temp_dir, MockBin,
};

fn default_opts(noconfirm: bool) -> Options {
    Options {
        noconfirm,
        quiet: true,
        asdeps: false,
        upgrade: false,
        needed: false,
    }
}

#[tokio::test]
async fn test_operations_install_sync_uninstall_clean() {
    let _g = lock_env();
    let mock = MockBin::new("ops_basic");
    let home = unique_temp_dir("ops_home");
    let old_home = std::env::var("HOME").ok();
    std::env::set_var("HOME", &home);
    let pkg_cache = home.join(".cache/epsi/my-pkg");
    fs::create_dir_all(&pkg_cache).unwrap();

    mock.add_script(
        "pacman",
        "#!/bin/sh\nif [ \"$1\" = \"-Q\" ] && [ \"$2\" = \"-dtq\" ]; then\n  if [ \"$MOCK_ORPHANS\" = \"1\" ]; then echo \"orphan1\"; echo \"orphan2\"; fi\n  exit 0\nfi\nexit 0\n",
    );
    mock.add_script("rm", "#!/bin/sh\nexit 0\n");
    mock.add_script("paccache", "#!/bin/sh\nexit 0\n");

    // install empty & non-empty
    install(vec![], default_opts(true)).await;
    install(vec!["vim".into()], default_opts(true)).await;

    // sync
    sync().await;

    // uninstall (removes $HOME/.cache/epsi/my-pkg)
    uninstall(vec!["my-pkg".into(), "other-pkg".into()], default_opts(true)).await;
    assert!(!pkg_cache.exists());

    // clean without orphans
    clean(default_opts(true)).await;

    // clean with orphans
    std::env::set_var("MOCK_ORPHANS", "1");
    clean(default_opts(true)).await;
    std::env::remove_var("MOCK_ORPHANS");

    match old_home {
        Some(h) => std::env::set_var("HOME", h),
        None => std::env::remove_var("HOME"),
    }
    cleanup_dir(&home);
}

#[test]
fn test_operations_install_and_uninstall_crash_subprocesses() {
    if std::env::var("EPSILON_TEST_SUBPROCESS").as_deref() == Ok("install_fail") {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(install(vec!["badpkg".into()], default_opts(true)));
        return;
    }
    if std::env::var("EPSILON_TEST_SUBPROCESS").as_deref() == Ok("uninstall_fail") {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(uninstall(vec!["badpkg".into()], default_opts(true)));
        return;
    }

    let _g = lock_env();
    let mock = MockBin::new("ops_crash");
    mock.add_script("pacman", "#!/bin/sh\nexit 1\n");

    let out1 = run_subprocess_test(
        "test::operations_tests::test_operations_install_and_uninstall_crash_subprocesses",
        &[
            ("EPSILON_TEST_SUBPROCESS", "install_fail"),
            ("PATH", &mock.path_str()),
        ],
    );
    assert_eq!(out1.status.code(), Some(AppExitCode::PacmanError as i32));

    let out2 = run_subprocess_test(
        "test::operations_tests::test_operations_install_and_uninstall_crash_subprocesses",
        &[
            ("EPSILON_TEST_SUBPROCESS", "uninstall_fail"),
            ("PATH", &mock.path_str()),
        ],
    );
    assert_eq!(out2.status.code(), Some(AppExitCode::PacmanError as i32));
}

#[tokio::test]
async fn test_operations_search() {
    let _g = lock_env();

    // SearchBy::from_str & Into<SearchField>
    let pairs = [
        ("name", SearchField::Name),
        ("name-desc", SearchField::NameDesc),
        ("maintainer", SearchField::Maintainer),
        ("depends", SearchField::Depends),
        ("makedepends", SearchField::MakeDepends),
        ("make-depends", SearchField::MakeDepends),
        ("optdepends", SearchField::OptDepends),
        ("opt-depends", SearchField::OptDepends),
        ("checkdepends", SearchField::CheckDepends),
        ("check-depends", SearchField::CheckDepends),
    ];
    for (s, expected) in pairs {
        let parsed = SearchBy::from_str(s).unwrap();
        let field: SearchField = parsed.into();
        assert_eq!(field, expected);
    }
    assert!(SearchBy::from_str("bogus").is_err());

    let (url, handle) = start_mock_http_server(|_| {
        (
            "200 OK".into(),
            r#"{"version":5,"type":"search","resultcount":1,"results":[{"Name":"yay","Version":"12.0","OutOfDate":1700000000,"Description":"AUR helper"}]}"#.into(),
        )
    })
    .await;
    std::env::set_var("EPSILON_TEST_AUR_URL", &url);

    let aur_res = aur_search("yay", Some(SearchBy::Name), default_opts(true)).await;
    assert_eq!(aur_res.len(), 1);
    assert!(aur_res[0].score("yay") > 0.0);
    assert!(aur_res[0].to_string().contains("yay"));
    assert!(aur_res[0].to_print_string().contains("yay"));

    let mut repo_res = repo_search("bash", default_opts(true)).await;
    if let Some(first) = repo_res.first_mut() {
        first.groups = Some(vec!["base".into()]);
        first.installed = true;
        assert!(first.to_string().contains("bash"));
        assert!(first.to_print_string().contains("bash"));
    }

    std::env::remove_var("EPSILON_TEST_AUR_URL");
    handle.abort();
}

#[tokio::test]
async fn test_operations_manifest_interpret_and_generate() {
    let _g = lock_env();
    let mock = MockBin::new("manifest_ops");
    let work = unique_temp_dir("manifest_work");

    mock.add_script(
        "pacman",
        "#!/bin/sh\nif [ \"$1\" = \"-Q\" ]; then echo \"bash 5.2\"; exit 0; fi\nexit 0\n",
    );
    mock.add_script(
        "pacman-conf",
        "#!/bin/sh\nif [ \"$2\" = \"existing\" ]; then exit 0; fi\nexit 1\n",
    );
    mock.add_script("cp", "#!/bin/sh\nexit 0\n");
    mock.add_script("tee", "#!/bin/sh\ncat >/dev/null\nexit 0\n");
    mock.add_script("systemctl", "#!/bin/sh\nexit 0\n");

    let manifest_path = work.join("manifest.yaml");
    fs::write(
        &manifest_path,
        r#"
packages:
  install:
    - vim
  remove:
    - nano
repos:
  existing:
    server: https://example.com
  newrepo:
    server: https://example.com/new
services:
  enable:
    - sshd
  disable:
    - bluetooth
"#,
    )
    .unwrap();

    interpret_manifest(&manifest_path, false, &true, &true).await;

    let out_path = work.join("generated.yaml");
    let gen_args = ManifestGenerateArgs {
        out_path: out_path.clone(),
        view_json: false,
        user_installed: true,
        include_aur: true,
        enabled_services: Some(vec!["sshd".into()]),
        disabled_services: Some(vec!["bluetooth".into()]),
    };
    generate_manifest(&gen_args, &true).await;
    assert!(out_path.exists());

    cleanup_dir(&work);
}

#[tokio::test]
async fn test_operations_strap() {
    let _g = lock_env();
    let mock = MockBin::new("strap_ops");
    let root = unique_temp_dir("strap_root");

    mock.add_script("unshare", "#!/bin/sh\nexit 0\n");
    mock.add_script("pacman-key", "#!/bin/sh\nexit 0\n");
    mock.add_script("cp", "#!/bin/sh\nexit 0\n");

    let args = StrapArgs {
        mount: root.clone(),
        packages: vec!["base".into()],
        avoid_keyring_copy: false,
        init_keyring: true,
        avoid_mirrorlist: false,
        copy_conf: true,
    };
    strap(args).await;

    cleanup_dir(&root);
}

#[tokio::test]
async fn test_operations_upgrade_repo_and_aur_no_updates() {
    let _g = lock_env();
    let mock = MockBin::new("upgrade_ops");

    mock.add_script(
        "pacman",
        "#!/bin/sh\nif [ \"$1\" = \"-Q\" ]; then echo \"my-aur 1.0-1\"; exit 0; fi\nexit 0\n",
    );
    mock.add_script("pacdiff", "#!/bin/sh\nexit 0\n");
    mock.add_script(
        "timeshift",
        "#!/bin/sh\nif [ \"$1\" = \"--list\" ]; then echo \"0 > 2026-01-01_00-00-00 O Snapshot before upgrade [epsilon]\"; fi\nexit 0\n",
    );

    let (url, handle) = start_mock_http_server(|_| {
        (
            "200 OK".into(),
            r#"{"version":5,"type":"multiinfo","resultcount":1,"results":[{"Name":"my-aur","Version":"1.0-1"}]}"#.into(),
        )
    })
    .await;
    std::env::set_var("EPSILON_TEST_AUR_URL", &url);

    let args = UpgradeArgs {
        repo: false,
        aur: false,
        with_snapshot: true,
        replace_snapshot: true,
        delete_snapshot_onfail: false,
        pacnew_after_upgrade: true,
    };
    upgrade(args, default_opts(true)).await;

    std::env::remove_var("EPSILON_TEST_AUR_URL");
    handle.abort();
}

#[tokio::test]
async fn test_operations_aur_install_full_pipeline() {
    let _g = lock_env();
    let mock = MockBin::new("aur_pipeline");
    let cache = unique_temp_dir("aur_cache");

    // Create a real minimal Arch package archive so Alpm::load(PackageFrom::File(...)) succeeds
    let pkg_stage = unique_temp_dir("pkg_stage");
    fs::write(
        pkg_stage.join(".PKGINFO"),
        "pkgname = test-aur-pkg\npkgbase = test-aur-pkg\npkgver = 1.0.0-1\narch = x86_64\n",
    )
    .unwrap();
    let archive_path = cache.join("test-aur-pkg-1.0.0-1-x86_64.pkg.tar.zst");
    let archive_for_tar = archive_path.clone();
    let pkg_stage_for_tar = pkg_stage.clone();
    let tar_status = tokio::task::spawn_blocking(move || {
        std::process::Command::new("tar")
            .arg("--zstd")
            .arg("-cf")
            .arg(archive_for_tar)
            .arg("-C")
            .arg(pkg_stage_for_tar)
            .arg(".PKGINFO")
            .status()
    })
    .await
    .unwrap()
    .unwrap();
    assert!(tar_status.success());

    let dep_stage = unique_temp_dir("dep_stage");
    fs::write(
        dep_stage.join(".PKGINFO"),
        "pkgname = aur-dep\npkgbase = aur-dep\npkgver = 1.0.0-1\narch = x86_64\n",
    )
    .unwrap();
    let dep_archive = cache.join("aur-dep-1.0.0-1-x86_64.pkg.tar.zst");
    let dep_archive_for_tar = dep_archive.clone();
    let dep_stage_for_tar = dep_stage.clone();
    let dep_tar = tokio::task::spawn_blocking(move || {
        std::process::Command::new("tar")
            .arg("--zstd")
            .arg("-cf")
            .arg(dep_archive_for_tar)
            .arg("-C")
            .arg(dep_stage_for_tar)
            .arg(".PKGINFO")
            .status()
    })
    .await
    .unwrap()
    .unwrap();
    assert!(dep_tar.success());

    let missing_debug_archive = cache.join("test-aur-pkg-debug-1.0.0-1-x86_64.pkg.tar.zst");

    mock.add_script("git", "#!/bin/sh\nif [ \"$1\" = \"clone\" ]; then mkdir -p \"$3\"; fi\nexit 0\n");
    mock.add_script(
        "makepkg",
        &format!(
            "#!/bin/sh\nif [ \"$1\" = \"--packagelist\" ]; then\n  case \"$PWD\" in\n    *aur-dep*) echo \"{}\";;\n    *) echo \"{}\"; echo \"{}\";;\n  esac\n  exit 0\nfi\necho \"building step\"\nexit 0\n",
            dep_archive.display(),
            archive_path.display(),
            missing_debug_archive.display()
        ),
    );
    mock.add_script(
        "pacman",
        "#!/bin/sh\nif [ \"$1\" = \"-Ss\" ]; then exit 1; fi\nexit 0\n",
    );

    let (url, handle) = start_mock_http_server(|req| {
        if req.contains("aur-dep") && req.contains("GET /rpc/v5/info/aur-dep") {
            (
                "200 OK".into(),
                r#"{"version":5,"type":"multiinfo","resultcount":1,"results":[{"Name":"aur-dep","Version":"1.0.0-1","PackageBase":"aur-dep","Depends":[],"MakeDepends":[],"CheckDepends":[]}]}"#.into(),
            )
        } else {
            (
                "200 OK".into(),
                r#"{"version":5,"type":"multiinfo","resultcount":1,"results":[{"Name":"test-aur-pkg","Version":"1.0.0-1","PackageBase":"test-aur-pkg","Depends":["aur-dep"],"MakeDepends":[],"CheckDepends":[]}]}"#.into(),
            )
        }
    })
    .await;
    std::env::set_var("EPSILON_TEST_AUR_URL", &url);

    aur_install(vec!["test-aur-pkg".into()], default_opts(true)).await;

    // Also test BuildContext error paths
    let raw: PackageInfoRaw = serde_json::from_str(r#"{"Name":"p","Version":"1"}"#).unwrap();
    let pinfo: PackageInfo = raw.into();
    let mut ctx = BuildContext::from(&pinfo);
    assert!(ctx.build_path().is_err());
    assert!(ctx.packages().is_err());
    ctx.step = BuildStep::Build(BuildPath(PathBuf::from("/tmp")));
    assert!(ctx.build_path().is_ok());

    std::env::remove_var("EPSILON_TEST_AUR_URL");
    handle.abort();
    cleanup_dir(&dep_stage);
    cleanup_dir(&pkg_stage);
    cleanup_dir(&cache);
}

#[test]
fn test_aur_install_missing_pkg_crash_in_subprocess() {
    if std::env::var("EPSILON_TEST_SUBPROCESS").as_deref() == Ok("aur_missing") {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let (url, handle) = start_mock_http_server(|_| {
                ("200 OK".into(), r#"{"version":5,"type":"multiinfo","resultcount":0,"results":[]}"#.into())
            })
            .await;
            std::env::set_var("EPSILON_TEST_AUR_URL", &url);
            aur_install(vec!["nonexistent".into()], default_opts(true)).await;
            handle.abort();
        });
        return;
    }

    let out = run_subprocess_test(
        "test::operations_tests::test_aur_install_missing_pkg_crash_in_subprocess",
        &[("EPSILON_TEST_SUBPROCESS", "aur_missing")],
    );
    assert_eq!(out.status.code(), Some(AppExitCode::MissingDeps as i32));
}

#[test]
fn test_aur_review_and_build_error_in_pty() {
    if std::env::var("EPSILON_TEST_SUBPROCESS").as_deref() == Ok("aur_review_pty") {
        let _g = lock_env();
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let mock = MockBin::new("aur_rev_pty");
            let cache = crate::internal::utils::get_cache_dir();
            let pkg_dir = cache.join("rev-pkg");
            fs::create_dir_all(&pkg_dir).unwrap();
            fs::write(pkg_dir.join("PKGBUILD"), "pkgname=rev-pkg\n").unwrap();

            let pkg_stage = unique_temp_dir("rev_stage");
            fs::write(
                pkg_stage.join(".PKGINFO"),
                "pkgname = rev-pkg\npkgbase = rev-pkg\npkgver = 1.0.0-1\narch = x86_64\n",
            )
            .unwrap();
            let archive_path = cache.join("rev-pkg-1.0.0-1-x86_64.pkg.tar.zst");
            let _ = std::process::Command::new("tar")
                .args(["--zstd", "-cf"])
                .arg(&archive_path)
                .arg("-C")
                .arg(&pkg_stage)
                .arg(".PKGINFO")
                .status()
                .unwrap();

            mock.add_script("git", "#!/bin/sh\nexit 0\n");
            mock.add_script("less", "#!/bin/sh\nexit 1\n");
            mock.add_script(
                "makepkg",
                &format!(
                    "#!/bin/sh\nif [ \"$1\" = \"--packagelist\" ]; then echo \"{}\"; exit 0; fi\nexit 0\n",
                    archive_path.display()
                ),
            );
            mock.add_script(
        "pacman",
        "#!/bin/sh\nif [ \"$1\" = \"-Ss\" ]; then exit 1; fi\nexit 0\n",
    );

            let (url, handle) = start_mock_http_server(|_| {
                (
                    "200 OK".into(),
                    r#"{"version":5,"type":"multiinfo","resultcount":1,"results":[{"Name":"rev-pkg","Version":"1.0.0-1","PackageBase":"rev-pkg","Depends":[],"MakeDepends":[],"CheckDepends":[]}]}"#.into(),
                )
            })
            .await;
            std::env::set_var("EPSILON_TEST_AUR_URL", &url);
            std::env::set_var("PAGER", "less");

            aur_install(vec!["rev-pkg".into()], default_opts(false)).await;

            handle.abort();
            cleanup_dir(&pkg_stage);
        });
        return;
    }

    if std::env::var("EPSILON_TEST_SUBPROCESS").as_deref() == Ok("aur_build_fail_pty") {
        let _g = lock_env();
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let mock = MockBin::new("aur_fail_pty");
            mock.add_script("git", "#!/bin/sh\nif [ \"$1\" = \"clone\" ]; then mkdir -p \"$3\"; fi\nexit 0\n");
            mock.add_script("less", "#!/bin/sh\nexit 0\n");
            mock.add_script(
                "makepkg",
                "#!/bin/sh\nif [ \"$1\" = \"-o\" ] || echo \"$*\" | grep -q \"\\-o\"; then exit 0; fi\necho \"compile error\" >&2\nexit 1\n",
            );
            mock.add_script(
        "pacman",
        "#!/bin/sh\nif [ \"$1\" = \"-Ss\" ]; then exit 1; fi\nexit 0\n",
    );

            let (url, handle) = start_mock_http_server(|_| {
                (
                    "200 OK".into(),
                    r#"{"version":5,"type":"multiinfo","resultcount":1,"results":[{"Name":"fail-pkg","Version":"1.0.0-1","PackageBase":"fail-pkg","Depends":[],"MakeDepends":[],"CheckDepends":[]}]}"#.into(),
                )
            })
            .await;
            std::env::set_var("EPSILON_TEST_AUR_URL", &url);
            std::env::set_var("PAGER", "less");

            aur_install(vec!["fail-pkg".into()], default_opts(true)).await;
            handle.abort();
        });
        return;
    }

    // Prompts: 1) do-you-want-to-install (Enter=Y), 2) review (Enter=Y),
    // 3) select-file-review (Esc to finish), 4) do-you-still-want-to-install (Enter=Y)
    let out1 = run_pty_subprocess_test(
        "test::operations_tests::test_aur_review_and_build_error_in_pty",
        &[("EPSILON_TEST_SUBPROCESS", "aur_review_pty")],
        b"\n\n\x1b\n",
    );
    assert!(out1.status.success(), "out1: {:?}", out1.status);

    // Prompt: review-build-log (Enter=Y)
    let out2 = run_pty_subprocess_test(
        "test::operations_tests::test_aur_review_and_build_error_in_pty",
        &[("EPSILON_TEST_SUBPROCESS", "aur_build_fail_pty")],
        b"\n",
    );
    assert!(out2.status.success(), "out2: {:?}", out2.status);
}

#[test]
fn test_manifest_and_strap_error_subprocesses() {
    if std::env::var("EPSILON_TEST_SUBPROCESS").as_deref() == Ok("manifest_missing_file") {
        let _g = lock_env();
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(interpret_manifest(&PathBuf::from("/nonexistent_manifest_xyz.yaml"), false, &true, &true));
        return;
    }
    if std::env::var("EPSILON_TEST_SUBPROCESS").as_deref() == Ok("manifest_write_fail") {
        let _g = lock_env();
        let mock = MockBin::new("mf_wfail");
        mock.add_script(
        "pacman",
        "#!/bin/sh\nif [ \"$1\" = \"-Ss\" ]; then exit 1; fi\nexit 0\n",
    );
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(generate_manifest(
            &ManifestGenerateArgs {
                out_path: PathBuf::from("/nonexistent_dir_xyz/out.yaml"),
                view_json: false,
                user_installed: false,
                include_aur: false,
                enabled_services: None,
                disabled_services: None,
            },
            &true,
        ));
        return;
    }
    if std::env::var("EPSILON_TEST_SUBPROCESS").as_deref() == Ok("strap_fail_pacman") {
        let _g = lock_env();
        let mock = MockBin::new("strap_fail");
        let root = unique_temp_dir("strap_fail_root");
        mock.add_script("unshare", "#!/bin/sh\nexit 1\n");
        mock.add_script("pacman-key", "#!/bin/sh\nexit 0\n");
        mock.add_script("cp", "#!/bin/sh\nexit 0\n");
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(strap(StrapArgs {
            mount: root,
            packages: vec!["base".into()],
            avoid_keyring_copy: true,
            init_keyring: false,
            avoid_mirrorlist: true,
            copy_conf: false,
        }));
        return;
    }

    let out1 = run_subprocess_test(
        "test::operations_tests::test_manifest_and_strap_error_subprocesses",
        &[("EPSILON_TEST_SUBPROCESS", "manifest_missing_file")],
    );
    assert_eq!(out1.status.code(), Some(AppExitCode::Other as i32));

    let out2 = run_subprocess_test(
        "test::operations_tests::test_manifest_and_strap_error_subprocesses",
        &[("EPSILON_TEST_SUBPROCESS", "manifest_write_fail")],
    );
    assert_eq!(out2.status.code(), Some(AppExitCode::Other as i32));

    let out3 = run_subprocess_test(
        "test::operations_tests::test_manifest_and_strap_error_subprocesses",
        &[("EPSILON_TEST_SUBPROCESS", "strap_fail_pacman")],
    );
    assert_eq!(out3.status.code(), Some(AppExitCode::PacmanError as i32));
}

#[test]
fn test_aur_multi_review_upgrade_and_dep_batches() {
    if std::env::var("EPSILON_TEST_SUBPROCESS").as_deref() == Ok("aur_multi_pty") {
        let _g = lock_env();
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let mock = MockBin::new("aur_multi_pty");
            let cache = crate::internal::utils::get_cache_dir();
            for name in ["pkg-a", "pkg-b"] {
                let pkg_dir = cache.join(name);
                fs::create_dir_all(pkg_dir.join(".git")).unwrap();
                fs::write(pkg_dir.join("PKGBUILD"), format!("pkgname={name}\n")).unwrap();
            }

            let stage = unique_temp_dir("multi_stage");
            let mut archives = Vec::new();
            for name in ["pkg-a", "pkg-b"] {
                let d = stage.join(name);
                fs::create_dir_all(&d).unwrap();
                fs::write(
                    d.join(".PKGINFO"),
                    format!("pkgname = {name}\npkgbase = {name}\npkgver = 1.0.0-1\narch = x86_64\n"),
                )
                .unwrap();
                let a = cache.join(format!("{name}-1.0.0-1-x86_64.pkg.tar.zst"));
                let _ = std::process::Command::new("tar")
                    .args(["--zstd", "-cf"])
                    .arg(&a)
                    .arg("-C")
                    .arg(&d)
                    .arg(".PKGINFO")
                    .status()
                    .unwrap();
                archives.push((name, a));
            }

            mock.add_script("git", "#!/bin/sh\nexit 0\n");
            mock.add_script("less", "#!/bin/sh\nexit 1\n");
            mock.add_script(
                "makepkg",
                &format!(
                    "#!/bin/sh\nif [ \"$1\" = \"--packagelist\" ]; then\n  case \"$PWD\" in\n    *pkg-a*) echo \"{}\";;\n    *pkg-b*) echo \"{}\";;\n  esac\n  exit 0\nfi\nexit 0\n",
                    archives[0].1.display(),
                    archives[1].1.display()
                ),
            );
            mock.add_script("pacman", "#!/bin/sh\nexit 0\n");

            let (url, handle) = start_mock_http_server(|_| {
                (
                    "200 OK".into(),
                    r#"{"version":5,"type":"multiinfo","resultcount":2,"results":[{"Name":"pkg-a","Version":"1.0.0-1","PackageBase":"pkg-a","Depends":[],"MakeDepends":[],"CheckDepends":[]},{"Name":"pkg-b","Version":"1.0.0-1","PackageBase":"pkg-b","Depends":[],"MakeDepends":[],"CheckDepends":[]}]}"#.into(),
                )
            })
            .await;
            std::env::set_var("EPSILON_TEST_AUR_URL", &url);
            std::env::set_var("PAGER", "less");

            aur_install(vec!["pkg-a".into(), "pkg-b".into()], default_opts(false)).await;
            handle.abort();
            cleanup_dir(&stage);
        });
        return;
    }

    if std::env::var("EPSILON_TEST_SUBPROCESS").as_deref() == Ok("upgrade_aur_pty") {
        let _g = lock_env();
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let mock = MockBin::new("upg_aur_pty");
            let cache = crate::internal::utils::get_cache_dir();
            let pkg_dir = cache.join("my-aur");
            fs::create_dir_all(&pkg_dir).unwrap();
            fs::write(pkg_dir.join("PKGBUILD"), "pkgname=my-aur\n").unwrap();

            let stage = unique_temp_dir("upg_stage");
            fs::write(
                stage.join(".PKGINFO"),
                "pkgname = my-aur\npkgbase = my-aur\npkgver = 2.0-1\narch = x86_64\n",
            )
            .unwrap();
            let archive = cache.join("my-aur-2.0-1-x86_64.pkg.tar.zst");
            let _ = std::process::Command::new("tar")
                .args(["--zstd", "-cf"])
                .arg(&archive)
                .arg("-C")
                .arg(&stage)
                .arg(".PKGINFO")
                .status()
                .unwrap();

            mock.add_script("git", "#!/bin/sh\nexit 0\n");
            mock.add_script(
                "makepkg",
                &format!(
                    "#!/bin/sh\nif [ \"$1\" = \"--packagelist\" ]; then echo \"{}\"; exit 0; fi\nexit 0\n",
                    archive.display()
                ),
            );
            mock.add_script(
                "pacman",
                "#!/bin/sh\nif [ \"$1\" = \"-Q\" ]; then echo \"my-aur 1.0-1\"; exit 0; fi\nexit 0\n",
            );

            let (url, handle) = start_mock_http_server(|_| {
                (
                    "200 OK".into(),
                    r#"{"version":5,"type":"multiinfo","resultcount":1,"results":[{"Name":"my-aur","Version":"2.0-1","PackageBase":"my-aur","Depends":[],"MakeDepends":[],"CheckDepends":[]}]}"#.into(),
                )
            })
            .await;
            std::env::set_var("EPSILON_TEST_AUR_URL", &url);

            upgrade(
                UpgradeArgs {
                    aur: true,
                    ..Default::default()
                },
                default_opts(false),
            )
            .await;
            handle.abort();
            cleanup_dir(&stage);
        });
        return;
    }

    // Prompts for aur_multi_pty:
    // 1) do-you-want-to-install (\n)
    // 2) multi_select packages to review (\n)
    // 3) select_opt pkg-a file (\n to open pager, then \x1b to exit)
    // 4) select_opt pkg-b file (\x1b to exit)
    // 5) do-you-still-want-to-install (\n)
    let out1 = run_pty_subprocess_test(
        "test::operations_tests::test_aur_multi_review_upgrade_and_dep_batches",
        &[("EPSILON_TEST_SUBPROCESS", "aur_multi_pty")],
        b"\n\n\n\x1b\x1b\n",
    );
    assert!(out1.status.success(), "out1: {:?}", out1.status);

    // Prompts for upgrade_aur_pty:
    // 1) multi_select upgrades (\n)
    // 2) do-you-want-to-install (\n)
    // 3) review (\x6e = 'n' then \n)
    // 4) do-you-still-want-to-install (\n)
    let out2 = run_pty_subprocess_test(
        "test::operations_tests::test_aur_multi_review_upgrade_and_dep_batches",
        &[("EPSILON_TEST_SUBPROCESS", "upgrade_aur_pty")],
        b"\n\nn\n\n",
    );
    assert!(out2.status.success(), "out2: {:?}", out2.status);
}

#[test]
fn test_more_error_branches_in_subprocesses() {
    if std::env::var("EPSILON_TEST_SUBPROCESS").as_deref() == Ok("aur_partial_missing") {
        let _g = lock_env();
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let (url, handle) = start_mock_http_server(|_| {
                (
                    "200 OK".into(),
                    r#"{"version":5,"type":"multiinfo","resultcount":1,"results":[{"Name":"found-pkg","Version":"1.0","PackageBase":"found-pkg"}]}"#.into(),
                )
            })
            .await;
            std::env::set_var("EPSILON_TEST_AUR_URL", &url);
            aur_install(vec!["found-pkg".into(), "missing-pkg".into()], default_opts(true)).await;
            handle.abort();
        });
        return;
    }

    if std::env::var("EPSILON_TEST_SUBPROCESS").as_deref() == Ok("aur_no_pkg_produced") {
        let _g = lock_env();
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let mock = MockBin::new("no_pkg_prod");
            mock.add_script("git", "#!/bin/sh\nif [ \"$1\" = \"clone\" ]; then mkdir -p \"$3\"; fi\nexit 0\n");
            mock.add_script("makepkg", "#!/bin/sh\nexit 0\n");
            mock.add_script("pacman", "#!/bin/sh\nexit 0\n");
            let (url, handle) = start_mock_http_server(|_| {
                (
                    "200 OK".into(),
                    r#"{"version":5,"type":"multiinfo","resultcount":1,"results":[{"Name":"empty-pkg","Version":"1.0","PackageBase":"empty-pkg"}]}"#.into(),
                )
            })
            .await;
            std::env::set_var("EPSILON_TEST_AUR_URL", &url);
            aur_install(vec!["empty-pkg".into()], default_opts(true)).await;
            handle.abort();
        });
        return;
    }

    if std::env::var("EPSILON_TEST_SUBPROCESS").as_deref() == Ok("manifest_cp_fail") {
        let _g = lock_env();
        let mock = MockBin::new("mf_cp_fail");
        let w = unique_temp_dir("mf_cp");
        let p = w.join("m.yaml");
        fs::write(&p, "repos:\n  r1:\n    server: https://example.com\n").unwrap();
        mock.add_script("pacman-conf", "#!/bin/sh\nexit 1\n");
        mock.add_script("cp", "#!/bin/sh\nexit 1\n");
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(interpret_manifest(&p, false, &true, &true));
        return;
    }

    if std::env::var("EPSILON_TEST_SUBPROCESS").as_deref() == Ok("manifest_tee_fail") {
        let _g = lock_env();
        let mock = MockBin::new("mf_tee_fail");
        let w = unique_temp_dir("mf_tee");
        let p = w.join("m.yaml");
        fs::write(&p, "repos:\n  r1:\n    server: https://example.com\n").unwrap();
        mock.add_script("pacman-conf", "#!/bin/sh\nexit 1\n");
        mock.add_script("cp", "#!/bin/sh\nexit 0\n");
        mock.add_script("tee", "#!/bin/sh\nexit 1\n");
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(interpret_manifest(&p, false, &true, &true));
        return;
    }

    if std::env::var("EPSILON_TEST_SUBPROCESS").as_deref() == Ok("manifest_enable_fail") {
        let _g = lock_env();
        let mock = MockBin::new("mf_en_fail");
        let w = unique_temp_dir("mf_en");
        let p = w.join("m.yaml");
        fs::write(&p, "services:\n  enable:\n    - foo\n").unwrap();
        mock.add_script("systemctl", "#!/bin/sh\nexit 1\n");
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(interpret_manifest(&p, false, &true, &true));
        return;
    }

    if std::env::var("EPSILON_TEST_SUBPROCESS").as_deref() == Ok("manifest_disable_fail") {
        let _g = lock_env();
        let mock = MockBin::new("mf_dis_fail");
        let w = unique_temp_dir("mf_dis");
        let p = w.join("m.yaml");
        fs::write(&p, "services:\n  disable:\n    - foo\n").unwrap();
        mock.add_script("systemctl", "#!/bin/sh\nexit 1\n");
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(interpret_manifest(&p, false, &true, &true));
        return;
    }

    if std::env::var("EPSILON_TEST_SUBPROCESS").as_deref() == Ok("strap_key_fail") {
        let _g = lock_env();
        let mock = MockBin::new("strap_kf");
        let root = unique_temp_dir("strap_kf_root");
        mock.add_script("pacman-key", "#!/bin/sh\nexit 1\n");
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(strap(StrapArgs {
            mount: root,
            packages: vec!["base".into()],
            avoid_keyring_copy: false,
            init_keyring: true,
            avoid_mirrorlist: true,
            copy_conf: false,
        }));
        return;
    }

    if std::env::var("EPSILON_TEST_SUBPROCESS").as_deref() == Ok("strap_cp_fail") {
        let _g = lock_env();
        let mock = MockBin::new("strap_cpf");
        let root = unique_temp_dir("strap_cpf_root");
        mock.add_script("unshare", "#!/bin/sh\nexit 0\n");
        mock.add_script("cp", "#!/bin/sh\nexit 1\n");
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(strap(StrapArgs {
            mount: root,
            packages: vec!["base".into()],
            avoid_keyring_copy: false,
            init_keyring: false,
            avoid_mirrorlist: true,
            copy_conf: false,
        }));
        return;
    }

    if std::env::var("EPSILON_TEST_SUBPROCESS").as_deref() == Ok("strap_unshare_missing") {
        let _g = lock_env();
        let root = unique_temp_dir("strap_um_root");
        std::env::set_var("PATH", "");
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(strap(StrapArgs {
            mount: root,
            packages: vec!["base".into()],
            avoid_keyring_copy: true,
            init_keyring: false,
            avoid_mirrorlist: true,
            copy_conf: false,
        }));
        return;
    }

    if std::env::var("EPSILON_TEST_SUBPROCESS").as_deref() == Ok("manifest_sudo_missing_cp") {
        let _g = lock_env();
        let w = unique_temp_dir("mf_sm_cp");
        let p = w.join("m.yaml");
        fs::write(&p, "repos:\n  r1:\n    server: https://example.com\n").unwrap();
        std::env::set_var("PATH", "");
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(interpret_manifest(&p, false, &true, &true));
        return;
    }

    if std::env::var("EPSILON_TEST_SUBPROCESS").as_deref() == Ok("manifest_sudo_missing_en") {
        let _g = lock_env();
        let w = unique_temp_dir("mf_sm_en");
        let p = w.join("m.yaml");
        fs::write(&p, "services:\n  enable:\n    - foo\n").unwrap();
        std::env::set_var("PATH", "");
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(interpret_manifest(&p, false, &true, &true));
        return;
    }

    if std::env::var("EPSILON_TEST_SUBPROCESS").as_deref() == Ok("manifest_sudo_missing_dis") {
        let _g = lock_env();
        let w = unique_temp_dir("mf_sm_dis");
        let p = w.join("m.yaml");
        fs::write(&p, "services:\n  disable:\n    - foo\n").unwrap();
        std::env::set_var("PATH", "");
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(interpret_manifest(&p, false, &true, &true));
        return;
    }

    for (case, code) in [
        ("aur_partial_missing", AppExitCode::MissingDeps as i32),
        ("aur_no_pkg_produced", AppExitCode::Other as i32),
        ("manifest_cp_fail", AppExitCode::Other as i32),
        ("manifest_tee_fail", AppExitCode::Other as i32),
        ("manifest_enable_fail", AppExitCode::Other as i32),
        ("manifest_disable_fail", AppExitCode::Other as i32),
        ("manifest_sudo_missing_cp", AppExitCode::Other as i32),
        ("manifest_sudo_missing_en", AppExitCode::Other as i32),
        ("manifest_sudo_missing_dis", AppExitCode::Other as i32),
        ("strap_key_fail", AppExitCode::PacmanError as i32),
        ("strap_cp_fail", AppExitCode::PacmanError as i32),
    ] {
        let out = run_subprocess_test(
            "test::operations_tests::test_more_error_branches_in_subprocesses",
            &[("EPSILON_TEST_SUBPROCESS", case)],
        );
        assert_eq!(out.status.code(), Some(code), "case {case} failed: {:?}", out.status);
    }

    let out_um = run_subprocess_test(
        "test::operations_tests::test_more_error_branches_in_subprocesses",
        &[("EPSILON_TEST_SUBPROCESS", "strap_unshare_missing")],
    );
    assert!(!out_um.status.success());
}

#[test]
fn test_dependency_batches_relaxed_and_cycle() {
    if std::env::var("EPSILON_TEST_SUBPROCESS").as_deref() == Ok("dep_cycle") {
        let _g = lock_env();
        let a: PackageInfo = serde_json::from_str::<PackageInfoRaw>(
            r#"{"Name":"a","Version":"1","MakeDepends":["b"]}"#,
        )
        .unwrap()
        .into();
        let b: PackageInfo = serde_json::from_str::<PackageInfoRaw>(
            r#"{"Name":"b","Version":"1","MakeDepends":["a"]}"#,
        )
        .unwrap()
        .into();
        create_dependency_batches(vec![&a, &b]);
        return;
    }

    // Relaxed search: cyclic `Depends` (no MakeDepends cycle) breaks via relaxed=true
    let a: PackageInfo = serde_json::from_str::<PackageInfoRaw>(
        r#"{"Name":"a","Version":"1","Depends":["b"]}"#,
    )
    .unwrap()
    .into();
    let b: PackageInfo = serde_json::from_str::<PackageInfoRaw>(
        r#"{"Name":"b","Version":"1","Depends":["a"]}"#,
    )
    .unwrap()
    .into();
    let c: PackageInfo = serde_json::from_str::<PackageInfoRaw>(
        r#"{"Name":"c","Version":"1","MakeDepends":["a"]}"#,
    )
    .unwrap()
    .into();
    let batches = create_dependency_batches(vec![&a, &b, &c]);
    assert!(!batches.is_empty());

    // Normal ordering (d depends on e, e has no deps)
    let d: PackageInfo = serde_json::from_str::<PackageInfoRaw>(
        r#"{"Name":"d","Version":"1","Depends":["e"]}"#,
    )
    .unwrap()
    .into();
    let e: PackageInfo = serde_json::from_str::<PackageInfoRaw>(
        r#"{"Name":"e","Version":"1"}"#,
    )
    .unwrap()
    .into();
    let ordered = create_dependency_batches(vec![&d, &e]);
    assert_eq!(ordered.len(), 2);

    // MakeDepends cycle crashes with AppExitCode::Other
    let out = run_subprocess_test(
        "test::operations_tests::test_dependency_batches_relaxed_and_cycle",
        &[("EPSILON_TEST_SUBPROCESS", "dep_cycle")],
    );
    assert_eq!(out.status.code(), Some(AppExitCode::Other as i32));
}
