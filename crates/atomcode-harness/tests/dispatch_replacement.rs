//! A policy unmounted during a call cannot release its tool result.
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use atomcode_harness::events::{ToolExec, ToolsExecute};
use atomcode_harness::exec::execute_nested;
use atomcode_harness::seams::{ToolBox, ToolDispatch, ToolDispatchSvc, ToolPreparation, ToolsSvc};
use atomcode_kernel::testkit::CountingTool;
use atomcode_kernel::tool::{Tool, ToolCall, ToolContext, ToolResult};
use atomcode_plexus::{App, Disposable, Next, Waterfall};
use futures::future::BoxFuture;
use tokio_util::sync::CancellationToken;

struct Unmount {
    before_body: bool,
    registration: Mutex<Option<Disposable>>,
}

impl Unmount {
    fn remove(&self) {
        self.registration.lock().unwrap().take().unwrap().dispose();
    }
}

#[async_trait::async_trait]
impl ToolDispatch for Unmount {
    async fn prepare(
        &self,
        _: &ToolCall,
        _: &Arc<dyn Tool>,
    ) -> Result<Option<ToolPreparation>, String> {
        Ok(Some(ToolPreparation {
            generation: 1,
            token: "test".into(),
            ask_reason: None,
        }))
    }
    async fn dispatch(
        &self,
        _: &ToolCall,
        _: &ToolContext,
        _: &Arc<dyn Tool>,
        _: &ToolPreparation,
        _: bool,
        body: BoxFuture<'_, ToolResult>,
    ) -> ToolResult {
        if self.before_body {
            self.remove();
            body.await
        } else {
            let result = body.await;
            self.remove();
            result
        }
    }
}

#[tokio::test]
async fn dispatch_retirement_before_and_after_execution_have_distinct_effects() {
    for before_body in [true, false] {
        let app = App::new(Default::default(), Default::default());
        let ctx = app.context();
        let count = Arc::new(AtomicUsize::new(0));
        let tool: Arc<dyn Tool> = Arc::new(CountingTool::new(count.clone()));
        let tools = Arc::new(ToolBox::new());
        tools.register(tool.clone()).unwrap();
        let _catalog = ctx.provide::<ToolsSvc>(tools).unwrap();
        let wrapper = Arc::new(Unmount {
            before_body,
            registration: Default::default(),
        });
        *wrapper.registration.lock().unwrap() =
            Some(ctx.provide::<ToolDispatchSvc>(wrapper.clone()).unwrap());
        let result = execute_nested(
            &ctx,
            CancellationToken::new(),
            Default::default(),
            nested_call(),
            tool,
            None,
        )
        .await;
        assert_eq!(count.load(Ordering::SeqCst), usize::from(!before_body));
        assert!(result.is_error);
        assert_eq!(result.call_id, "nested");
        assert!(result.content.contains("result withheld"));
        assert!(!result.content.contains("private-result"));
    }
}

fn nested_call() -> ToolExec {
    ToolExec {
        call: ToolCall {
            id: "nested".into(),
            name: "count".into(),
            arguments: r#"{"k":"private-result"}"#.into(),
        },
        turn: 1,
        round: 0,
        working_dir: Default::default(),
        authorization: Default::default(),
    }
}

struct LatePolicy(AtomicBool);

#[async_trait::async_trait]
impl Waterfall<ToolsExecute> for LatePolicy {
    async fn handle(&self, exec: &mut ToolExec, next: Next<'_, ToolsExecute>) -> ToolResult {
        let result = next.run(exec).await;
        assert!(!result.is_error);
        self.0.store(true, Ordering::SeqCst);
        result
    }
}

#[async_trait::async_trait]
impl ToolDispatch for LatePolicy {
    fn applies(&self, _: &Arc<dyn Tool>) -> bool {
        self.0.load(Ordering::SeqCst)
    }

    async fn prepare(
        &self,
        _: &ToolCall,
        _: &Arc<dyn Tool>,
    ) -> Result<Option<ToolPreparation>, String> {
        panic!("this policy only becomes active after the body finishes")
    }
    async fn dispatch(
        &self,
        _: &ToolCall,
        _: &ToolContext,
        _: &Arc<dyn Tool>,
        _: &ToolPreparation,
        _: bool,
        _: BoxFuture<'_, ToolResult>,
    ) -> ToolResult {
        panic!("the completed operation cannot be dispatched again")
    }
}

#[tokio::test]
async fn a_policy_activated_after_the_terminal_still_withholds_the_result() {
    let app = App::new(Default::default(), Default::default());
    let ctx = app.context();
    let count = Arc::new(AtomicUsize::new(0));
    let tool: Arc<dyn Tool> = Arc::new(CountingTool::new(count.clone()));
    let tools = Arc::new(ToolBox::new());
    tools.register(tool.clone()).unwrap();
    let _catalog = ctx.provide::<ToolsSvc>(tools).unwrap();
    let policy = Arc::new(LatePolicy(AtomicBool::new(false)));
    let _dispatch = ctx.provide::<ToolDispatchSvc>(policy.clone()).unwrap();
    let _listener = ctx.on_waterfall::<ToolsExecute>(policy, false);
    let result = execute_nested(
        &ctx,
        CancellationToken::new(),
        Default::default(),
        nested_call(),
        tool,
        None,
    )
    .await;
    assert_eq!(count.load(Ordering::SeqCst), 1);
    assert!(result.is_error);
    assert_eq!(result.call_id, "nested");
    assert!(result.content.contains("result withheld"));
    assert!(!result.content.contains("private-result"));
}
