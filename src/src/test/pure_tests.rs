use std::fs;

use clap::Parser;

use crate::args::{Args, Operation};
use crate::error::{AppError, AppResult, SilentUnwrap};
use crate::internal::clean;
use crate::internal::config::{Config, ConfigBase, ConfigBin, ConfigExtra};
use crate::internal::exit_code::AppExitCode;
use crate::internal::rpc::RPCError;
use crate::internal::structs::{Options, Sorted};
use crate::manifest::model::{Manifest, PackageActions, RepoSpec, ServiceActions};
use crate::test::helpers::{cleanup_dir, run_subprocess_test, unique_temp_dir};
use crate::{fl, fl_debug, fl_error, fl_info, fl_trace, fl_warn};

#[test]
fn test_operation_default_and_args_parse() {
    let op = Operation::default();
    assert!(matches!(op, Operation::Upgrade(_)));

    let args = Args::parse_from(["epsi", "-vv", "--noconfirm", "-q", "clean"]);
    assert_eq!(args.verbose, 2);
    assert!(args.no_confirm);
    assert!(args.quiet);
    assert!(matches!(args.subcommand, Some(Operation::Clean)));

    let args_install = Args::parse_from(["epsi", "-S", "vim", "--aur", "--needed"]);
    match args_install.subcommand {
        Some(Operation::Install(i)) => {
            assert_eq!(i.packages, vec!["vim"]);
            assert!(i.aur);
            assert!(i.needed);
        }
        other => panic!("unexpected: {other:?}"),
    }
}

#[test]
fn test_error_conversions_and_silent_unwrap_ok() {
    let io_err = std::io::Error::new(std::io::ErrorKind::NotFound, "missing");
    let app_err: AppError = io_err.into();
    assert!(app_err.to_string().contains("IoError"));

    let s_err: AppError = String::from("custom string error").into();
    assert_eq!(s_err.to_string(), "custom string error");

    let str_err: AppError = "custom str error".into();
    assert_eq!(str_err.to_string(), "custom str error");

    let rpc_err: AppError = RPCError::RPC("bad".into()).into();
    assert!(rpc_err.to_string().contains("AUR RPC call failed"));

    let _b = AppError::BuildStepViolation.to_string();
    let _be = AppError::BuildError {
        pkg_name: "foo".into(),
    }
    .to_string();
    let _uc = AppError::UserCancellation.to_string();
    let _md = AppError::MissingDependencies(vec!["a".into(), "b".into()]).to_string();
    let _mp = AppError::MakePkg("err".into()).to_string();
    let _nz = AppError::NonZeroExit.to_string();
    let _fe = AppError::FmtError(std::fmt::Error).to_string();

    let ok_res: AppResult<i32> = Ok(42);
    assert_eq!(ok_res.silent_unwrap(AppExitCode::Other), 42);
}

#[test]
fn test_silent_unwrap_err_exits_in_subprocess() {
    if std::env::var("EPSILON_TEST_SUBPROCESS").as_deref() == Ok("silent_unwrap_err") {
        let err_res: AppResult<i32> = Err(AppError::Other("boom".into()));
        err_res.silent_unwrap(AppExitCode::PacmanError);
    }

    let out = run_subprocess_test(
        "test::pure_tests::test_silent_unwrap_err_exits_in_subprocess",
        &[("EPSILON_TEST_SUBPROCESS", "silent_unwrap_err")],
    );
    assert_eq!(out.status.code(), Some(AppExitCode::PacmanError as i32));
}

#[test]
fn test_exit_codes() {
    assert_eq!(AppExitCode::RunAsRoot as i32, 1);
    assert_eq!(AppExitCode::FailedCreatingPaths as i32, 2);
    assert_eq!(AppExitCode::MissingDeps as i32, 3);
    assert_eq!(AppExitCode::UserCancellation as i32, 4);
    assert_eq!(AppExitCode::PacmanError as i32, 5);
    assert_eq!(AppExitCode::MakePkgError as i32, 7);
    assert_eq!(AppExitCode::MountError as i32, 8);
    assert_eq!(AppExitCode::RpcError as i32, 9);
    assert_eq!(AppExitCode::Other as i32, 63);
}

#[test]
fn test_clean_and_structs() {
    let input = vec![
        "pkg1=1.0.0".to_string(),
        "pkg2".to_string(),
        "pkg3>=2.0".to_string(),
    ];
    let cleaned = clean(&input);
    assert_eq!(cleaned, vec!["pkg1", "pkg2", "pkg3>"]);

    let sorted = Sorted::new(vec!["a".into()], vec!["b".into()], vec!["c".into()]);
    assert_eq!(sorted.repo, vec!["a"]);
    assert_eq!(sorted.aur, vec!["b"]);
    assert_eq!(sorted.nf, vec!["c"]);

    let opts = Options {
        noconfirm: true,
        quiet: false,
        asdeps: true,
        upgrade: false,
        needed: true,
    };
    let opts_copy = opts;
    assert!(opts_copy.noconfirm);
    assert!(opts_copy.asdeps);
    assert!(opts_copy.needed);
}

#[test]
fn test_i18n_macros() {
    let desc = fl!("description");
    assert!(!desc.is_empty());

    let msg = fl!("couldnt-find-packages", packages = "testpkg");
    assert!(!msg.is_empty());

    fl_debug!("description");
    fl_trace!("description");
    fl_info!("description");
    fl_warn!("description");
    fl_error!("description");
}

#[test]
fn test_config_read_write_and_get_in_subprocess() {
    if std::env::var("EPSILON_TEST_SUBPROCESS").as_deref() == Ok("config_rw") {
        // First read creates default config.toml in XDG_CONFIG_HOME/epsi
        let cfg1 = Config::read();
        assert!(cfg1.base.pacdiff_warn);
        assert!(cfg1.base.aur_verification_prompt);
        assert_eq!(cfg1.bin.sudo, "sudo");

        // Second read loads existing config.toml
        let cfg2 = Config::read();
        assert_eq!(cfg2.bin.sudo, "sudo");

        // Config::get returns static reference
        let cfg_static = Config::get();
        assert_eq!(cfg_static.bin.sudo, "sudo");

        // Exercise ConfigExtra & Default
        let extra = ConfigExtra::default();
        assert!(extra.uwu.is_none());
        let base = ConfigBase::default();
        assert!(base.pacdiff_warn);
        let bin = ConfigBin::default();
        assert_eq!(bin.sudo, "sudo");
        return;
    }

    let tmp = unique_temp_dir("config_rw");
    let out = run_subprocess_test(
        "test::pure_tests::test_config_read_write_and_get_in_subprocess",
        &[
            ("EPSILON_TEST_SUBPROCESS", "config_rw"),
            ("XDG_CONFIG_HOME", tmp.to_str().unwrap()),
        ],
    );
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    cleanup_dir(&tmp);
}

#[test]
fn test_manifest_model_yaml_and_json() {
    let yaml = r#"
packages:
  install:
    - vim
    - git
  remove:
    - nano
packages-aur:
  install:
    - yay
repos:
  custom:
    siglevel: Optional TrustAll
    server: https://example.com/$repo/$arch
services:
  enable:
    - NetworkManager
  disable:
    - bluetooth
"#;
    let m = Manifest::from_yaml_str(yaml).unwrap();
    assert_eq!(m.packages.install, vec!["vim", "git"]);
    assert_eq!(m.packages.remove, vec!["nano"]);
    assert_eq!(m.packages_aur.install, vec!["yay"]);
    assert_eq!(m.repos.get("custom").unwrap().server, "https://example.com/$repo/$arch");
    assert_eq!(m.services.enable, vec!["NetworkManager"]);
    assert_eq!(m.services.disable, vec!["bluetooth"]);

    let json = m.to_json_string().unwrap();
    assert!(json.contains("vim"));
    let yaml_out = m.to_yaml_string().unwrap();
    assert!(yaml_out.contains("NetworkManager"));

    assert!(Manifest::from_yaml_str(":::invalid: [yaml").is_err());

    let def = Manifest::default();
    assert!(def.packages.install.is_empty());
    let _ = PackageActions::default();
    let _ = RepoSpec::default();
    let _ = ServiceActions::default();
    let _ = fs::metadata(".");
}
