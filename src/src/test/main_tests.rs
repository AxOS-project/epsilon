use std::fs;

use crate::args::{
    Args, GenCompArgs, InstallArgs, ManifestApplyArgs, ManifestCommand, ManifestGenerateArgs,
    Operation, QueryArgs, RemoveArgs,
};
use crate::internal::exit_code::AppExitCode;
use crate::internal::structs::Options;
use crate::test::helpers::{
    cleanup_dir, lock_env, run_subprocess_test, start_mock_http_server, unique_temp_dir, MockBin,
};
use crate::{
    cmd_checkupdates, cmd_gencomp, cmd_install, cmd_manifest, cmd_query, cmd_remove, cmd_search,
    run_cli,
};

fn opts() -> Options {
    Options {
        noconfirm: true,
        quiet: true,
        asdeps: false,
        upgrade: false,
        needed: false,
    }
}

#[tokio::test]
async fn test_main_cmd_install_remove_query_checkupdates_manifest() {
    let _g = lock_env();
    let mock = MockBin::new("main_cmds");
    let work = unique_temp_dir("main_work");

    mock.add_script(
        "pacman",
        "#!/bin/sh\nif [ \"$1\" = \"-Q\" ]; then echo \"my-aur 1.0-1\"; exit 0; fi\nexit 0\n",
    );
    mock.add_script(
        "checkupdates",
        "#!/bin/sh\necho \"bash 5.2 -> 5.3\"\nexit 0\n",
    );

    let (url, handle) = start_mock_http_server(|_| {
        (
            "200 OK".into(),
            r#"{"version":5,"type":"search","resultcount":2,"results":[{"Name":"my-aur","Version":"2.0-1"},{"Name":"my-aur-bin","Version":"2.0-1"}]}"#.into(),
        )
    })
    .await;
    std::env::set_var("EPSILON_TEST_AUR_URL", &url);

    // cmd_search aur-only with 2 results (covers results.sort_by)
    cmd_search(
        InstallArgs {
            packages: vec!["my-aur".into()],
            aur: true,
            repo: false,
            needed: false,
            search: true,
            by: None,
        },
        opts(),
    )
    .await;

    // cmd_install repo-only
    cmd_install(
        InstallArgs {
            packages: vec!["bash".into()],
            aur: false,
            repo: true,
            needed: true,
            search: false,
            by: None,
        },
        opts(),
    )
    .await;

    // cmd_install both (bash in repo)
    cmd_install(
        InstallArgs {
            packages: vec!["bash".into()],
            aur: false,
            repo: false,
            needed: false,
            search: false,
            by: None,
        },
        opts(),
    )
    .await;

    // cmd_install search
    cmd_install(
        InstallArgs {
            packages: vec!["nonexistent_xyz_999".into()],
            aur: true,
            repo: false,
            needed: false,
            search: true,
            by: None,
        },
        opts(),
    )
    .await;

    // cmd_search repo-only (single result, no pager)
    cmd_search(
        InstallArgs {
            packages: vec!["bash-completion".into()],
            aur: false,
            repo: true,
            needed: false,
            search: true,
            by: None,
        },
        opts(),
    )
    .await;

    // cmd_remove
    cmd_remove(
        RemoveArgs {
            packages: vec!["bash".into()],
        },
        opts(),
    )
    .await;

    // cmd_query all variants
    cmd_query(QueryArgs::default()).await;
    cmd_query(QueryArgs {
        aur: true,
        repo: true,
        explicit: true,
        info: Some("bash".into()),
        owns: Some("/bin/sh".into()),
        pkgs: vec!["bash".into()],
    })
    .await;

    // cmd_checkupdates
    cmd_checkupdates().await;

    // cmd_manifest Apply & Generate
    let m_path = work.join("m.yaml");
    fs::write(&m_path, "packages:\n  install: []\n").unwrap();
    cmd_manifest(
        &ManifestCommand::Apply(ManifestApplyArgs {
            manifest_path: m_path,
            install_all: false,
        }),
        &true,
        &true,
    )
    .await;

    let out_path = work.join("out.yaml");
    cmd_manifest(
        &ManifestCommand::Generate(ManifestGenerateArgs {
            out_path: out_path.clone(),
            view_json: false,
            user_installed: false,
            include_aur: false,
            enabled_services: None,
            disabled_services: None,
        }),
        &true,
        &true,
    )
    .await;
    assert!(out_path.exists());

    std::env::remove_var("EPSILON_TEST_AUR_URL");
    handle.abort();
    cleanup_dir(&work);
}

#[test]
fn test_main_cmd_gencomp() {
    cmd_gencomp(&GenCompArgs {
        shell: "fig".into(),
    });
    cmd_gencomp(&GenCompArgs {
        shell: "fish".into(),
    });
}

#[test]
fn test_main_cmd_gencomp_errors_in_subprocess() {
    if std::env::var("EPSILON_TEST_SUBPROCESS").as_deref() == Ok("gencomp_zsh") {
        cmd_gencomp(&GenCompArgs {
            shell: "zsh".into(),
        });
        return;
    }
    if std::env::var("EPSILON_TEST_SUBPROCESS").as_deref() == Ok("gencomp_invalid") {
        cmd_gencomp(&GenCompArgs {
            shell: "not_a_shell".into(),
        });
        return;
    }

    let out1 = run_subprocess_test(
        "test::main_tests::test_main_cmd_gencomp_errors_in_subprocess",
        &[("EPSILON_TEST_SUBPROCESS", "gencomp_zsh")],
    );
    assert_eq!(out1.status.code(), Some(AppExitCode::Other as i32));

    let out2 = run_subprocess_test(
        "test::main_tests::test_main_cmd_gencomp_errors_in_subprocess",
        &[("EPSILON_TEST_SUBPROCESS", "gencomp_invalid")],
    );
    assert_eq!(out2.status.code(), Some(AppExitCode::Other as i32));
}

#[test]
fn test_run_cli_all_operations_in_subprocess() {
    if std::env::var("EPSILON_TEST_SUBPROCESS").as_deref() == Ok("run_cli_all") {
        let _g = lock_env();
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let mock = MockBin::new("run_cli_bin");
            mock.add_script("pacman", "#!/bin/sh\nexit 0\n");
            mock.add_script("paccache", "#!/bin/sh\nexit 0\n");
            mock.add_script("pacdiff", "#!/bin/sh\nexit 0\n");
            mock.add_script("rm", "#!/bin/sh\nexit 0\n");
            mock.add_script("checkupdates", "#!/bin/sh\nexit 0\n");
            mock.add_script("sudo", "#!/bin/sh\nif [ \"$1\" = \"-E\" ]; then shift; fi\nif [ \"$1\" = \"-v\" ]; then exit 0; fi\nexec \"$@\"\n");

            let (url, handle) = start_mock_http_server(|_| {
                ("200 OK".into(), r#"{"version":5,"type":"multiinfo","resultcount":0,"results":[]}"#.into())
            })
            .await;
            std::env::set_var("EPSILON_TEST_AUR_URL", &url);

            // Exercise all Operation arms via run_cli
            let m_path = crate::test::helpers::unique_temp_dir("cli_m").join("m.yaml");
            fs::create_dir_all(m_path.parent().unwrap()).unwrap();
            fs::write(&m_path, "packages:\n  install: []\n").unwrap();

            let mut first = true;
            for op in [
                Operation::Sync,
                Operation::Clean,
                Operation::Diff,
                Operation::CheckUpdates,
                Operation::GenComp(GenCompArgs { shell: "fig".into() }),
                Operation::Query(QueryArgs::default()),
                Operation::Remove(RemoveArgs { packages: vec!["bash".into()] }),
                Operation::Install(InstallArgs {
                    packages: vec!["bash".into()],
                    aur: false,
                    repo: true,
                    needed: false,
                    search: false,
                    by: None,
                }),
                Operation::Search(InstallArgs {
                    packages: vec!["nonexistent_xyz".into()],
                    aur: false,
                    repo: true,
                    needed: false,
                    search: false,
                    by: None,
                }),
                Operation::Upgrade(crate::args::UpgradeArgs { repo: true, ..Default::default() }),
                Operation::Manifest {
                    command: ManifestCommand::Apply(ManifestApplyArgs {
                        manifest_path: m_path.clone(),
                        install_all: false,
                    }),
                },
                Operation::Manifest {
                    command: ManifestCommand::Generate(ManifestGenerateArgs {
                        out_path: m_path.parent().unwrap().join("gen.yaml"),
                        view_json: false,
                        user_installed: false,
                        include_aur: false,
                        enabled_services: None,
                        disabled_services: None,
                    }),
                },
            ] {
                run_cli(Args {
                    subcommand: Some(op),
                    verbose: 0,
                    no_confirm: true,
                    quiet: true,
                    sudoloop: first,
                    cachedir: None,
                })
                .await;
                first = false;
            }
            cleanup_dir(m_path.parent().unwrap());
            handle.abort();
        });
        return;
    }

    let out = run_subprocess_test(
        "test::main_tests::test_run_cli_all_operations_in_subprocess",
        &[("EPSILON_TEST_SUBPROCESS", "run_cli_all")],
    );
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));

    if std::env::var("EPSILON_TEST_SUBPROCESS").as_deref() == Ok("run_cli_strap") {
        let _g = lock_env();
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let mock = MockBin::new("cli_strap");
            mock.add_script("sudo", "#!/bin/sh\nexit 0\n");
            let root = unique_temp_dir("cli_strap_root");
            run_cli(Args {
                subcommand: Some(Operation::Strap(crate::args::StrapArgs {
                    mount: root,
                    packages: vec!["base".into()],
                    avoid_keyring_copy: true,
                    init_keyring: false,
                    avoid_mirrorlist: true,
                    copy_conf: false,
                })),
                verbose: 0,
                no_confirm: true,
                quiet: true,
                sudoloop: false,
                cachedir: None,
            })
            .await;
        });
        return;
    }

    let out_strap = run_subprocess_test(
        "test::main_tests::test_run_cli_all_operations_in_subprocess",
        &[("EPSILON_TEST_SUBPROCESS", "run_cli_strap")],
    );
    assert!(out_strap.status.success() || out_strap.status.code() == Some(0));
}
