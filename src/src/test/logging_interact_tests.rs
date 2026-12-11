use std::collections::HashSet;
use std::process::Stdio;

use colored::Colorize;
use dialoguer::theme::Theme;
use fuzzy_matcher::skim::SkimMatcherV2;
use tokio::process::Command;

use crate::interact::theme::AmeTheme;
use crate::interact::{
    page_string, AmeFuzzySelect, AmeMultiSelect, AmePrompt, Interact, InteractOpt,
};
use crate::internal::dependencies::{DependencyCollection, DependencyInformation};
use crate::internal::rpc::{PackageInfo, PackageInfoRaw};
use crate::logging::fmt_builder::{FmtBuilder, FmtOptions};
use crate::logging::handler::{LogHandler, OutputType};
use crate::logging::output::print_dependency_list;
use crate::logging::piped_stdio::StdioReader;
use crate::logging::{init_logger, Printable, Verbosity};
use crate::test::helpers::{
    lock_env, run_pty_subprocess_test, run_subprocess_test, MockBin,
};

struct DummyPrintable(&'static str);
impl std::fmt::Display for DummyPrintable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}
impl Printable for DummyPrintable {}

#[test]
fn test_fmt_builder_and_printable() {
    let p = DummyPrintable("hello");
    assert_eq!(p.to_print_string(), "hello");

    let mut b = FmtBuilder::new();
    let owned = String::from("owned ");
    let borrowed_str = String::from("refstr ");
    b.options(FmtOptions { colored: false })
        .append("lit ")
        .append(owned)
        .append(&borrowed_str)
        .append("red ".red())
        .append(None::<&str>)
        .append(Some("opt "))
        .append_if(true, || "yes")
        .append_if(false, || "no");

    let uncolored = b.to_string();
    assert!(uncolored.contains("lit owned refstr red opt yes"));
    assert!(!uncolored.contains("no"));

    b.options(FmtOptions { colored: true });
    let colored = b.build();
    assert!(colored.contains("lit"));
}

#[test]
fn test_verbosity_and_log_handler() {
    let _g = lock_env();
    assert_eq!(Verbosity::from(0), Verbosity::Info);
    assert_eq!(Verbosity::from(1), Verbosity::Debug);
    assert_eq!(Verbosity::from(2), Verbosity::Trace);
    assert_eq!(Verbosity::from(99), Verbosity::Info);

    let handler = LogHandler::default();
    handler.set_verbosity(Verbosity::Trace);
    handler.set_uwu_enabled(true);
    handler.log_error("err".into());
    handler.log_warning("warn".into());
    handler.log_info("info".into());
    handler.log_debug("debug".into());
    handler.log_trace("trace".into());
    handler.set_uwu_enabled(false);
    handler.print_list(["a", "b"], ", ", 2);
    handler.print_newline();
    handler.flush();

    // Buffer + suspend/unsuspend
    {
        let _s = handler.suspend();
        handler.log_info("buffered".into());
    }

    // Progress + MultiProgress
    let pb = handler.new_progress_spinner();
    handler.log_info("during progress".into());
    handler.flush();
    pb.finish_and_clear();

    let _mp = handler.new_multi_progress();
    let pb2 = handler.new_progress_spinner();
    handler.log_info("during multi".into());
    pb2.finish_and_clear();

    // Also test non-loggable branches when verbosity is Error
    handler.set_verbosity(Verbosity::Error);
    handler.log_warning("skip".into());
    handler.log_info("skip".into());
    handler.log_debug("skip".into());
    handler.log_trace("skip".into());
    handler.set_verbosity(Verbosity::Trace);
    // Test log_error when verbosity is above Error? Error is 0 (lowest), so test flush on MultiProgress
    let _mp2 = handler.new_multi_progress();
    handler.flush();
    let s2 = handler.suspend();
    handler.log_info("buffered2".into());
    handler.reset_output_type();
    std::mem::forget(s2);
    handler.flush();
}

#[test]
fn test_init_logger_and_fmt_layer_in_subprocess() {
    if std::env::var("EPSILON_TEST_SUBPROCESS").as_deref() == Ok("init_logger") {
        let _g = lock_env();
        init_logger(Verbosity::Info);
        // Span with no fields + disabled trace event
        let empty_span = tracing::info_span!("empty_span");
        let _e0 = empty_span.enter();
        tracing::trace!("filtered_out");
        drop(_e0);
        drop(empty_span);

        // Now trace level with fields
        crate::logging::get_logger().set_verbosity(Verbosity::Trace);
        let span = tracing::trace_span!("test_span", key = "val");
        let _enter = span.enter();
        tracing::error!("e");
        tracing::warn!("w");
        tracing::info!("i");
        tracing::info!(custom_field = 123);
        tracing::debug!("d");
        tracing::trace!("t");
        drop(_enter);
        drop(span);
        return;
    }

    let out = run_subprocess_test(
        "test::logging_interact_tests::test_init_logger_and_fmt_layer_in_subprocess",
        &[("EPSILON_TEST_SUBPROCESS", "init_logger")],
    );
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
}

#[tokio::test]
async fn test_stdio_reader() {
    let mut child = Command::new("sh")
        .arg("-c")
        .arg("printf '\\nline1\\n'; printf '\\nline2\\n' >&2")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let mut reader = StdioReader::new(stdout, stderr);

    let mut lines = Vec::new();
    while let Ok(line) = reader.read_line().await {
        lines.push(line);
    }
    let _ = child.wait().await;
    assert!(lines.contains(&"line1".to_string()) || lines.contains(&"line2".to_string()));
}

#[tokio::test]
async fn test_logging_output_dependency_list() {
    let _g = lock_env();
    let mock = MockBin::new("log_output");
    mock.add_script("pacman", "#!/bin/sh\necho \"aur-installed 1.0\"\nexit 0\n");

    let aur_inst: PackageInfo = serde_json::from_str::<PackageInfoRaw>(
        r#"{"Name":"aur-installed","Version":"1.0","NumVotes":5}"#,
    )
    .unwrap()
    .into();
    let aur_uninst: PackageInfo = serde_json::from_str::<PackageInfoRaw>(
        r#"{"Name":"aur-uninstalled","Version":"2.0","NumVotes":1}"#,
    )
    .unwrap()
    .into();

    let empty_deps = DependencyInformation {
        depends: DependencyCollection::default(),
        make_depends: DependencyCollection::default(),
        check_depends: DependencyCollection::default(),
    };
    assert!(print_dependency_list(&[empty_deps]).await);

    let full_deps = DependencyInformation {
        depends: DependencyCollection {
            aur: vec![aur_inst.clone()],
            repo: vec!["repo1".into()],
            not_found: vec![],
        },
        make_depends: DependencyCollection {
            aur: vec![aur_uninst.clone()],
            repo: vec!["repo2".into()],
            not_found: vec![],
        },
        check_depends: DependencyCollection {
            aur: vec![aur_inst],
            repo: vec!["repo3".into()],
            not_found: vec![],
        },
    };
    assert!(!print_dependency_list(&[full_deps]).await);
    let _ = HashSet::<String>::new();
    let _ = OutputType::Stdout;
}

#[test]
fn test_ame_theme_all_methods() {
    let _g = lock_env();
    let theme = AmeTheme::get();
    let mut buf = String::new();

    theme.format_prompt(&mut buf, "Prompt").unwrap();
    theme.format_error(&mut buf, "Err").unwrap();
    theme.format_confirm_prompt(&mut buf, "Confirm", None).unwrap();
    theme.format_confirm_prompt(&mut buf, "Confirm", Some(true)).unwrap();
    theme.format_confirm_prompt(&mut buf, "", Some(false)).unwrap();
    theme.format_confirm_prompt_selection(&mut buf, "C", Some(true)).unwrap();
    theme.format_confirm_prompt_selection(&mut buf, "", Some(false)).unwrap();
    theme.format_confirm_prompt_selection(&mut buf, "C", None).unwrap();
    theme.format_confirm_prompt_selection(&mut buf, "", None).unwrap();
    theme.format_input_prompt(&mut buf, "In", None).unwrap();
    theme.format_input_prompt(&mut buf, "In", Some("def")).unwrap();
    theme.format_input_prompt(&mut buf, "", Some("def")).unwrap();
    theme.format_input_prompt_selection(&mut buf, "In", "sel").unwrap();
    theme.format_password_prompt(&mut buf, "Pw").unwrap();
    theme.format_password_prompt_selection(&mut buf, "Pw").unwrap();
    theme.format_select_prompt(&mut buf, "Sel").unwrap();
    theme.format_select_prompt_selection(&mut buf, "Sel", "a").unwrap();
    theme.format_multi_select_prompt(&mut buf, "MSel").unwrap();
    theme.format_sort_prompt(&mut buf, "Sort").unwrap();
    theme.format_multi_select_prompt_selection(&mut buf, "M", &[]).unwrap();
    theme.format_multi_select_prompt_selection(&mut buf, "M", &["a", "b"]).unwrap();
    theme.format_sort_prompt_selection(&mut buf, "S", &["a"]).unwrap();
    theme.format_select_prompt_item(&mut buf, "item", true).unwrap();
    theme.format_select_prompt_item(&mut buf, "item", false).unwrap();
    theme.format_multi_select_prompt_item(&mut buf, "item", true, true).unwrap();
    theme.format_multi_select_prompt_item(&mut buf, "item", false, false).unwrap();
    theme.format_sort_prompt_item(&mut buf, "item", true, true).unwrap();
    theme.format_sort_prompt_item(&mut buf, "item", false, true).unwrap();
    theme.format_sort_prompt_item(&mut buf, "item", false, false).unwrap();
    theme.format_fuzzy_select_prompt(&mut buf, "Fuz", "abc", 1).unwrap();
    theme.format_fuzzy_select_prompt(&mut buf, "", "abc", 5).unwrap();

    let matcher = SkimMatcherV2::default();
    theme
        .format_fuzzy_select_prompt_item(&mut buf, "hello", true, true, &matcher, "el")
        .unwrap();
    theme
        .format_fuzzy_select_prompt_item(&mut buf, "hello", true, true, &matcher, "zzzz")
        .unwrap();
    theme
        .format_fuzzy_select_prompt_item(&mut buf, "hello", false, false, &matcher, "zz")
        .unwrap();

    assert!(!buf.is_empty());
}

#[test]
fn test_interact_pty_widgets_and_pager() {
    if std::env::var("EPSILON_TEST_SUBPROCESS").as_deref() == Ok("pty_prompt") {
        let mut p = AmePrompt::new("Continue?");
        p.default_yes();
        assert!(p.interact());
        let mut p2 = AmePrompt::new("Continue2?");
        p2.default_no();
        assert!(!p2.interact());
        let mut p3 = AmePrompt::new("Continue3?");
        assert!(p3.interact());
        return;
    }
    if std::env::var("EPSILON_TEST_SUBPROCESS").as_deref() == Ok("pty_select") {
        let mut s = AmeFuzzySelect::new("Pick");
        s.items(["one", "two"]);
        assert_eq!(s.interact(), 0);
        let mut s2 = AmeFuzzySelect::new("PickOpt");
        s2.items(["one", "two"]);
        assert_eq!(s2.interact_opt(), Some(0));
        return;
    }
    if std::env::var("EPSILON_TEST_SUBPROCESS").as_deref() == Ok("pty_multiselect") {
        let mut m = AmeMultiSelect::new("Multi");
        m.items(["a", "b"]);
        assert_eq!(m.interact(), vec![0, 1]);
        return;
    }
    if std::env::var("EPSILON_TEST_SUBPROCESS").as_deref() == Ok("pty_pager") {
        page_string("hello\nworld").unwrap();
        return;
    }

    let out1 = run_pty_subprocess_test(
        "test::logging_interact_tests::test_interact_pty_widgets_and_pager",
        &[("EPSILON_TEST_SUBPROCESS", "pty_prompt")],
        b"\n\ny\n",
    );
    assert!(out1.status.success());

    let out2 = run_pty_subprocess_test(
        "test::logging_interact_tests::test_interact_pty_widgets_and_pager",
        &[("EPSILON_TEST_SUBPROCESS", "pty_select")],
        b"\n\n",
    );
    assert!(out2.status.success());

    let out3 = run_pty_subprocess_test(
        "test::logging_interact_tests::test_interact_pty_widgets_and_pager",
        &[("EPSILON_TEST_SUBPROCESS", "pty_multiselect")],
        b"\n",
    );
    assert!(out3.status.success());

    let out4 = run_pty_subprocess_test(
        "test::logging_interact_tests::test_interact_pty_widgets_and_pager",
        &[("EPSILON_TEST_SUBPROCESS", "pty_pager")],
        b"q",
    );
    assert!(out4.status.success());
}
