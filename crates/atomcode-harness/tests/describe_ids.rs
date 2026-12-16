//! A description belongs to the row that wrote it.
//!
//! `describe_self` keys what each row says by id, and the row that wrote a
//! description takes it away when it goes. Two rows under one id therefore
//! share one description: whichever leaves first takes the other's words with
//! it. That is the failure `docs/adr/0019` records, and it is why
//! `skills-advert` is a row of its own rather than a paragraph inside the
//! skills row.
//!
//! The two shell rows are twins — a product mounts one and disables the other,
//! because they claim the same tool names — and both of them say that the
//! person can see and stop the background jobs they create. So they must not
//! share an id: a tree that has both, and then loses one, must still be able
//! to tell the model about `/work`.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use atomcode_harness::seams::{Aspect, OperationsSvc};
use atomcode_harness::{bundle, plugins};
use atomcode_plexus::{App, ConfigTree, Layer};

#[ctor::ctor]
fn _isolate_atomcode_home() {
    atomcode_kernel::test_support::isolate_home();
}

/// A directory of this test's own.
///
/// **Each criterion gets its own.** The session log is written under the
/// process-wide home, so two criteria sharing it would share a log — and
/// what one of them writes is then the other's to read.
fn scratch(tag: &str) -> PathBuf {
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("describe-ids-{}-{tag}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch");
    dir
}

/// Both shell rows, with the tools they claim excluded so that they can be
/// mounted at the same time — the point of the test is two rows that both
/// have something to say, which the catalog's duplicate-name rule otherwise
/// forbids.
///
/// The exclusion is the honest way to get there: the rows really do claim the
/// same names, and a tree that has both would be one the catalog refuses.
fn tree(sessions: &Path) -> ConfigTree {
    // The base bundle already mounts `tool-bash-world` and has `tool-bash`
    // present but disabled; this tree enables the second one as well, which
    // is the arrangement the test needs.
    let rows = format!(
        r#"
[[patch]]
id = "tool-bash"
disabled = false

[[patch]]
id = "tools"
config = {{ exclude = ["tool-bash:*", "tool-bash-world:*"] }}

[[patch]]
id = "llm"
name = "llm-replay"
config = {{ script = [{{ text = "ok" }}] }}

[[patch]]
id = "session-persistence-jsonl"
config = {{ root = {root} }}
"#,
        root = bundle::toml_string(&sessions.to_string_lossy()),
    );
    let tree = ConfigTree::from_layers([
        bundle::base().expect("base"),
        Layer::from_toml(&rows).expect("rows"),
    ])
    // **The error explains itself.** The exclusion above is what lets the two
    // shell rows be mounted at once; if the tree cannot be built, the reader
    // needs to know which of the two halves failed rather than being handed
    // a bare "tree".
    .unwrap_or_else(|error| {
        panic!(
            "the test tree could not be built: {error}\n\
             it mounts both shell rows (`tool-bash` and `tool-bash-world`), so the \
             tools row excludes the names they claim: \
             exclude = [\"tool-bash:*\", \"tool-bash-world:*\"]"
        )
    });
    // **Both rows must really be in the tree.** The premise of every
    // assertion below is that two rows say this and one of them leaves —
    // and a tree that mounted only one would make those assertions pass
    // for the wrong reason. Asserted here, once, where the tree is built.
    let mut active: Vec<&str> = tree
        .active()
        .map(|entry| entry.id.as_str())
        .filter(|id| id.starts_with("tool-bash"))
        .collect();
    active.sort_unstable();
    assert_eq!(
        active,
        vec!["tool-bash", "tool-bash-world"],
        "both shell rows must be mounted for this test to mean anything"
    );
    tree
}

async fn start(tag: &str) -> App {
    let sessions = scratch(tag);
    let mut app = App::new(plugins::catalog(), tree(&sessions));
    app.start().await.expect("must mount");
    app
}

/// What the rows say about themselves.
fn said(app: &App) -> String {
    let ctx = app.context();
    ctx.service::<OperationsSvc>()
        .unwrap()
        .render(Aspect::Operations, &ctx)
        .join("\n")
}

/// The topic ids the rows registered under.
fn topics(app: &App) -> Vec<String> {
    let mut ids = app.context().service::<OperationsSvc>().unwrap().ids();
    ids.sort();
    ids
}

/// The shell topics that are currently registered.
fn shell_topics(app: &App) -> Vec<String> {
    topics(app)
        .into_iter()
        .filter(|id| SHELL_TOPICS.contains(&id.as_str()))
        .collect()
}

/// The two shell rows' topics.
const SHELL_TOPICS: &[&str] = &["tool-bash", "tool-bash-world"];

/// The sentence both shell rows make about background jobs.
const ADVICE: &str = "BACKGROUND JOBS";

/// One row leaving takes away **its own** words, not the other's.
///
/// The two shell rows are twins and both say this. A tree with both mounted
/// that then loses one must still be able to tell the model about `/work` —
/// under a shared id, the row that left took the surviving row's sentence
/// with it, and the model stopped being told.
///
/// The row that leaves here is the **world** one, so the survivor is the
/// local one.
#[tokio::test]
async fn a_description_belongs_to_the_row_that_wrote_it() {
    let mut app = start("local-stays").await;
    // **Both** rows registered, each under its own topic — that is the
    // premise, and the topic id is what says *which* row said it. Counting
    // the sentence instead would prove less: it could not tell the two rows
    // apart, and it would break if the advice were ever said twice.
    let registered = shell_topics(&app);
    assert_eq!(
        registered, SHELL_TOPICS,
        "both shell rows registered, each under its own topic"
    );

    app.patch(
        &Layer::from_toml("[[patch]]\nid = \"tool-bash-world\"\ndisabled = true\n").expect("patch"),
    )
    .await
    .expect("a patch that disables one row");

    // **The leaving row's topic is gone** — it took its own words with it —
    // and the surviving row's is still there.
    let registered = shell_topics(&app);
    assert_eq!(
        registered,
        vec!["tool-bash"],
        "the row that left took its own topic with it, and the survivor kept its own"
    );
    // **And the survivor's words are still in front of the model.** A topic
    // id that is registered but says nothing would pass the assertions above
    // while the model learns nothing about `/work` — which is the failure this
    // whole file exists to catch.
    //
    // **The body, not only the heading.** A sentence that said "BACKGROUND
    // JOBS" and nothing else would pass a check for the heading while
    // telling the model nothing about how to use it.
    let said = said(&app);
    assert!(
        said.contains(ADVICE),
        "the row that stayed still says it:\n{said}"
    );
    assert!(said.contains("/work"), "and it says how to use it:\n{said}");
}

/// The other direction: the row that stayed is the **world** one.
///
/// Without this, a fix that simply deleted the advice from one row would
/// pass — the surviving row would keep saying it, and the model would never
/// be told about `/work` in a tree that mounts the other twin.
#[tokio::test]
async fn a_description_belongs_to_the_row_that_wrote_it_the_other_way_round() {
    let mut app = start("world-stays").await;
    app.patch(
        &Layer::from_toml("[[patch]]\nid = \"tool-bash\"\ndisabled = true\n").expect("patch"),
    )
    .await
    .expect("a patch that disables one row");

    let registered = shell_topics(&app);
    assert_eq!(
        registered,
        vec!["tool-bash-world"],
        "the other way round: the world row is the one that stayed"
    );
    // **And it still says it.** The topic being registered is not the same
    // as the words being there — a mutation that dropped the advice would
    // leave the topic registered and the model told nothing.
    let said = said(&app);
    assert!(
        said.contains(ADVICE),
        "the row that stayed still says it:\n{said}"
    );
    assert!(said.contains("/work"), "and it says how to use it:\n{said}");
}
