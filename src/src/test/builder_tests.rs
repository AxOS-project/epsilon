use std::fs;
use std::path::PathBuf;

use crate::builder::git::{GitCloneBuilder, GitPullBuilder, GitResetBuilder};
use crate::builder::makepkg::MakePkgBuilder;
use crate::builder::paccache::PaccacheBuilder;
use crate::builder::pacdiff::PacdiffBuilder;
use crate::builder::pacman::{
    PacmanColor, PacmanDatabasesSyncBuilder, PacmanInstallBuilder, PacmanQueryBuilder,
    PacmanSearchBuilder, PacmanUninstallBuilder, PacmanUpgradeBuilder,
};
use crate::builder::pager::PagerBuilder;
use crate::builder::rm::RmBuilder;
use crate::error::AppError;
use crate::internal::structs::Options;
use crate::test::helpers::{cleanup_dir, lock_env, unique_temp_dir, MockBin};

#[tokio::test]
async fn test_git_builders_success_and_error() {
    let _guard = lock_env();
    let mock = MockBin::new("git_builders");
    let log_file = mock.dir.join("git.log");

    mock.add_script(
        "git",
        &format!(
            "#!/bin/sh\necho \"$@\" >> {}\nif [ \"$MOCK_FAIL\" = \"1\" ]; then echo \"git failed\" >&2; exit 1; fi\nexit 0\n",
            log_file.display()
        ),
    );

    GitCloneBuilder::default()
        .url("https://aur.archlinux.org/pkg.git")
        .directory(&mock.dir)
        .clone()
        .await
        .unwrap();

    GitPullBuilder::default()
        .directory(&mock.dir)
        .pull()
        .await
        .unwrap();

    GitResetBuilder::default()
        .directory(&mock.dir)
        .reset()
        .await
        .unwrap();

    let logged = fs::read_to_string(&log_file).unwrap();
    assert!(logged.contains("clone https://aur.archlinux.org/pkg.git"));
    assert!(logged.contains("pull"));
    assert!(logged.contains("reset HEAD --hard"));

    std::env::set_var("MOCK_FAIL", "1");
    let err1 = GitCloneBuilder::default().url("u").directory(&mock.dir).clone().await;
    let err2 = GitPullBuilder::default().directory(&mock.dir).pull().await;
    let err3 = GitResetBuilder::default().directory(&mock.dir).reset().await;
    std::env::remove_var("MOCK_FAIL");

    assert!(err1.is_err());
    assert!(err2.is_err());
    assert!(err3.is_err());
}

#[tokio::test]
async fn test_makepkg_builder_all_flags_and_packagelist() {
    let _guard = lock_env();
    let mock = MockBin::new("makepkg_builder");
    let work_dir = unique_temp_dir("makepkg_work");

    mock.add_script(
        "makepkg",
        "#!/bin/sh\nif [ \"$1\" = \"--packagelist\" ]; then\n  if [ \"$MOCK_FAIL\" = \"1\" ]; then echo \"pkglist err\" >&2; exit 1; fi\n  echo \"/tmp/foo-1.0-1-x86_64.pkg.tar.zst\"\n  exit 0\nfi\nif [ \"$MOCK_FAIL\" = \"1\" ]; then echo \"makepkg err\" >&2; exit 1; fi\nexit 0\n",
    );

    MakePkgBuilder::default()
        .directory(&work_dir)
        .clean(true)
        .no_deps(true)
        .no_build(true)
        .no_prepare(true)
        .as_deps(true)
        .skip_pgp(true)
        .needed(true)
        .force(true)
        .run()
        .await
        .unwrap();

    let mut child = MakePkgBuilder::default()
        .directory(&work_dir)
        .spawn()
        .unwrap();
    assert!(child.wait().await.unwrap().success());

    let list = MakePkgBuilder::package_list(&work_dir).await.unwrap();
    assert_eq!(list, vec![PathBuf::from("/tmp/foo-1.0-1-x86_64.pkg.tar.zst")]);

    std::env::set_var("MOCK_FAIL", "1");
    let run_err = MakePkgBuilder::default().directory(&work_dir).run().await.unwrap_err();
    assert!(matches!(run_err, AppError::MakePkg(_)));
    let list_err = MakePkgBuilder::package_list(&work_dir).await.unwrap_err();
    assert!(matches!(list_err, AppError::Other(_)));
    std::env::remove_var("MOCK_FAIL");

    cleanup_dir(&work_dir);
}

#[tokio::test]
async fn test_paccache_pacdiff_pager_rm_builders() {
    let _guard = lock_env();
    let mock = MockBin::new("misc_builders");

    mock.add_script("paccache", "#!/bin/sh\nexit 0\n");
    mock.add_script(
        "pacdiff",
        "#!/bin/sh\nif [ \"$MOCK_FAIL\" = \"1\" ]; then echo \"pacdiff err\" >&2; exit 1; fi\necho \"/etc/pacman.conf.pacnew\"\nexit 0\n",
    );
    mock.add_script("less", "#!/bin/sh\nexit 0\n");
    mock.add_script("rm", "#!/bin/sh\nexit 0\n");

    PaccacheBuilder::default()
        .set_keep(2)
        .keep_ins_pkgs(true)
        .quiet_output(true)
        .remove()
        .await
        .unwrap();

    let out = PacdiffBuilder::list().await.unwrap();
    assert!(out.stdout.contains("pacnew"));
    PacdiffBuilder::pacdiff().await.unwrap();

    std::env::set_var("MOCK_FAIL", "1");
    assert!(PacdiffBuilder::list().await.is_err());
    std::env::remove_var("MOCK_FAIL");

    std::env::set_var("PAGER", "less");
    PagerBuilder::default().path("/tmp/dummy").open().await.unwrap();
    std::env::remove_var("PAGER");

    RmBuilder::default()
        .recursive(true)
        .force(true)
        .directory("/tmp/nonexistent_mock_target")
        .build()
        .await
        .unwrap();
}

#[tokio::test]
async fn test_pacman_builders() {
    let _guard = lock_env();
    let mock = MockBin::new("pacman_builders");

    mock.add_script(
        "pacman",
        "#!/bin/sh\nif [ \"$MOCK_FAIL\" = \"1\" ]; then exit 1; fi\necho \"vim 9.0-1\"\necho \"git 2.40-1\"\nexit 0\n",
    );

    let opts = Options {
        noconfirm: true,
        quiet: true,
        asdeps: true,
        upgrade: false,
        needed: true,
    };

    PacmanInstallBuilder::from_options(opts)
        .packages(["vim"])
        .install()
        .await
        .unwrap();

    PacmanInstallBuilder::default()
        .files(["/tmp/pkg.tar.zst"])
        .install()
        .await
        .unwrap();

    PacmanQueryBuilder::all().query().await.unwrap();
    PacmanQueryBuilder::foreign()
        .color(PacmanColor::Always)
        .explicit(true)
        .package("vim".into())
        .packages(["git".into()])
        .query()
        .await
        .unwrap();
    PacmanQueryBuilder::native()
        .color(PacmanColor::Never)
        .query()
        .await
        .unwrap();
    PacmanQueryBuilder::info().query().await.unwrap();
    PacmanQueryBuilder::orphaned().query().await.unwrap();
    let res = PacmanQueryBuilder::owns().query_with_output().await.unwrap();
    assert_eq!(res.len(), 2);
    assert_eq!(res[0].name, "vim");
    assert_eq!(res[0].version, "9.0-1");

    let str_out = PacmanQueryBuilder::all().query_as_string_output().await.unwrap();
    assert!(str_out.stdout.contains("vim 9.0-1"));

    let found = PacmanSearchBuilder::default()
        .query("vim")
        .query("editor")
        .search()
        .await
        .unwrap();
    assert!(found);

    PacmanUpgradeBuilder::default()
        .no_confirm(true)
        .quiet(true)
        .upgrade()
        .await
        .unwrap();

    PacmanUninstallBuilder::default()
        .packages(["vim"])
        .no_confirm(true)
        .no_save(true)
        .recursive(true)
        .uninstall()
        .await
        .unwrap();

    PacmanDatabasesSyncBuilder::default().sync().await.unwrap();
}
