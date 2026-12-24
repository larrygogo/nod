//! The TypeScript types of what the window receives from the commands in `app` (`ui/bindings/index.ts`), generated
//! from the Rust types so the two cannot drift apart. `cargo test` fails when the file is out of date;
//! `NOD_WRITE_BINDINGS=1 cargo test bindings` writes it.

use std::path::PathBuf;

use ts_rs::{Config, TS};

fn generated() -> String {
    // the numbers sent are JSON numbers, never bigints
    let cfg = Config::new().with_large_int("number");
    let decls = [
        crate::app::commands::view::Overview::decl(&cfg),
        crate::supervisor::Status::decl(&cfg),
        crate::supervisor::DeliveryCheck::decl(&cfg),
        crate::review::TaskNote::decl(&cfg),
        crate::supervisor::ExecutionTask::decl(&cfg),
        crate::supervisor::ExecutionView::decl(&cfg),
        crate::app::commands::view::Row::decl(&cfg),
        crate::record::linked::LinkedMember::decl(&cfg),
        crate::record::linked::LinkedPlan::decl(&cfg),
        crate::record::linked::LinkedReview::decl(&cfg),
        crate::record::linked::ContractFact::decl(&cfg),
        crate::record::linked::ContractEdge::decl(&cfg),
        crate::engine::linked::LinkedPreview::decl(&cfg),
        crate::feedback::FeedbackView::decl(&cfg),
        crate::feedback::FeedbackRequest::decl(&cfg),
        crate::feedback::Lesson::decl(&cfg),
        crate::app::commands::view::FindingView::decl(&cfg),
        crate::app::commands::view::RoundView::decl(&cfg),
        crate::doctor::Check::decl(&cfg),
        crate::plugins::form::Plugin::decl(&cfg),
        crate::plugins::form::Field::decl(&cfg),
        crate::plugins::form::Badge::decl(&cfg),
        crate::app::commands::github::GithubSession::decl(&cfg),
        crate::forge::github_auth::DeviceCode::decl(&cfg),
        crate::app::commands::github::GithubPoll::decl(&cfg),
        crate::notify::feishu_auth::DeviceCode::decl(&cfg),
        crate::app::commands::feishu::FeishuConnect::decl(&cfg),
        crate::app::commands::feishu::FeishuPoll::decl(&cfg),
        crate::notify::feishu_auth::Who::decl(&cfg),
        crate::update::State::decl(&cfg),
        crate::reviewer::models::Listed::decl(&cfg),
        crate::config::ApiModel::decl(&cfg),
        crate::config::ApiEngine::decl(&cfg),
        crate::config::Avatar::decl(&cfg),
        crate::config::PoolModel::decl(&cfg),
    ];
    let mut out = String::from(
        "// Generated from the Rust types (src-tauri/src/bindings.rs). Do not edit: run\n\
         // `NOD_WRITE_BINDINGS=1 cargo test bindings` in src-tauri after changing them.\n",
    );
    for d in decls {
        out.push('\n');
        out.push_str("export ");
        out.push_str(&d);
        out.push('\n');
    }
    let mut normalized = out
        .lines()
        .map(str::trim_end)
        .collect::<Vec<_>>()
        .join("\n");
    normalized.push('\n');
    normalized
}

fn file() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../ui/bindings/index.ts")
}

#[test]
fn bindings_are_current() {
    let want = generated();
    if std::env::var("NOD_WRITE_BINDINGS").as_deref() == Ok("1") {
        std::fs::create_dir_all(file().parent().unwrap()).unwrap();
        std::fs::write(file(), &want).unwrap();
        return;
    }
    let have = std::fs::read_to_string(file())
        .unwrap_or_default()
        .replace("\r\n", "\n");
    assert!(
        have == want,
        "ui/bindings/index.ts is out of date: run `NOD_WRITE_BINDINGS=1 cargo test bindings` in src-tauri"
    );
}
