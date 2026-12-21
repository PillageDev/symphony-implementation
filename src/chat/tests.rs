use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

use axum::{Json, Router, extract::State, http::HeaderMap, routing::post};
use tokio::{net::TcpListener, task::JoinHandle};

use super::*;
use crate::tracker::{Tracker, chat::ProposalInput};

#[derive(Default)]
struct TestService {
    writes: AtomicUsize,
    changed: AtomicBool,
}

struct Fixture {
    chat: Chat,
    snapshot: Snapshot,
    service: Arc<TestService>,
    server: JoinHandle<()>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl Fixture {
    async fn start() -> Self {
        let mock = Arc::new(TestService::default());
        let router = Router::new()
            .route("/graphql", post(linear))
            .route("/responses", post(model))
            .with_state(mock.clone());
        let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", server.local_addr().unwrap());
        let task = tokio::spawn(async move { axum::serve(server, router).await.unwrap() });
        let workflow = format!(
            "---\ntracker:\n  kind: linear\n  provider:\n    api_key: tracker-test-key\n    endpoint: {endpoint}/graphql\n    project_slug: release\n---\n"
        );
        let config = Arc::new(Config::parse(Path::new("/tmp/WORKFLOW.md"), &workflow).unwrap());
        let snapshot = Snapshot {
            state: json!({"counts": {"running": 1}, "running": [
                {"issue_identifier":"TEST-1","issue_title":"A test issue","not_for_model":"private"},
            ]}),
            tracker: Some(Tracker::new(Tracker::client().unwrap(), config)),
            ..Snapshot::default()
        };
        let provider = Provider {
            client: Client::builder().no_proxy().build().unwrap(),
            endpoint: format!("{endpoint}/responses"),
            key: "model-test-key".into(),
            model: "mock-model".into(),
        };
        Self {
            chat: Chat {
                provider: Some(provider),
                turns: Semaphore::new(3),
                proposals: Mutex::default(),
            },
            snapshot,
            service: mock,
            server: task,
        }
    }

    async fn ask(&self, operator: Operator, question: &str) -> ChatReply {
        let request = ChatRequest {
            attachments: Vec::new(),
            messages: vec![Message {
                role: Role::User,
                content: question.into(),
            }],
        };
        self.chat
            .answer(operator, &self.snapshot, request)
            .await
            .unwrap()
    }

    async fn decide(
        &self,
        owner: Operator,
        id: &str,
        approve: bool,
    ) -> Result<Option<WriteResult>, ChatError> {
        self.chat
            .decide(
                owner,
                &self.snapshot,
                Decision {
                    proposal_id: id.into(),
                    approve,
                },
            )
            .await
    }
}

async fn model(headers: HeaderMap, Json(body): Json<Value>) -> Json<Value> {
    assert_eq!(headers["authorization"], "Bearer model-test-key");
    assert_eq!(body["store"], false);
    assert!(!body.to_string().contains("private"));
    let input = body["input"].as_array().unwrap();
    let question = input[1]["content"].as_str().unwrap();
    if input.last().unwrap()["type"] == "function_call_output" {
        let data: Value =
            serde_json::from_str(input.last().unwrap()["output"].as_str().unwrap()).unwrap();
        let answer = match question {
            "Progress?" => {
                assert_eq!(data["nodes"][0]["progress"], 0.5);
                "Release is 50% complete."
            }
            "Labels?" => {
                assert_eq!(data["nodes"][0]["name"], "symphony");
                "One label is symphony."
            }
            _ => {
                assert_eq!(data["status"], "awaiting_operator_approval");
                "Review the proposed update."
            }
        };
        return Json(
            json!({"output": [{"type":"message","role":"assistant","content":[{"type":"output_text","text":answer}]}]}),
        );
    }
    let (tool, arguments) = match question {
        "Progress?" => ("linear_projects", json!({"query": null, "cursor": null})),
        "Labels?" => ("linear_labels", json!({"query": null, "cursor": null})),
        _ => (
            "propose_linear_change",
            json!({"change":{
                "operation":"update_issue","issue":"TEST-1","title":null,"description":null,"priority":null,"status":"Done",
            }}),
        ),
    };
    Json(
        json!({"output": [{"type":"function_call","call_id":"call_mock","name":tool,"arguments":arguments.to_string()}]}),
    )
}

async fn linear(
    State(service): State<Arc<TestService>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Json<Value> {
    assert_eq!(headers["authorization"], "tracker-test-key");
    let query = body["query"].as_str().unwrap();
    let variables = &body["variables"];
    let data = if query.contains("query ChatProjects") {
        let filter = &variables["filter"];
        assert!(
            filter["slugId"]["eq"] == "release" || filter["or"][0]["slugId"]["eq"] == "release"
        );
        json!({"projects":{"nodes":[{"id":"mock-release","slugId":"release","name":"Release","url":"https://linear.app/test/project/release","progress":0.5}],"pageInfo":{"hasNextPage":false}}})
    } else if query.contains("query ChatTeams") {
        assert_eq!(variables["filter"]["key"]["eqIgnoreCase"], "TEST");
        json!({"teams":{"nodes":[{"id":"test-team","key":"TEST","name":"Test Team"}],"pageInfo":{"hasNextPage":false}}})
    } else if query.contains("query ChatLabels") {
        json!({"issueLabels":{"nodes":[{"name":"symphony"}],"pageInfo":{"hasNextPage":false}}})
    } else if query.contains("query ChatIssue(") {
        assert!(matches!(
            variables["id"].as_str(),
            Some("TEST-1" | "test-issue-id")
        ));
        let version = if service.changed.load(Ordering::SeqCst) {
            "after"
        } else {
            "before"
        };
        json!({"issue":{"id":"test-issue-id","identifier":"TEST-1","title":"A test issue","updatedAt":version,
            "project":{"slugId":"release"},"team":{"id":"test-team"},"url":"https://linear.app/test/issue/TEST-1"}})
    } else if query.contains("query ChatStates") {
        assert_eq!(variables["filter"]["team"]["id"]["eq"], "test-team");
        json!({"workflowStates":{"nodes":[{"id":"state-done","name":"Done"}]}})
    } else if query.contains("mutation ChatUpdate") {
        assert_eq!(variables["id"], "test-issue-id");
        assert_eq!(variables["input"], json!({"stateId":"state-done"}));
        service.writes.fetch_add(1, Ordering::SeqCst);
        json!({"issueUpdate":{"success":true,"issue":{"url":"https://linear.app/test/issue/TEST-1"}}})
    } else if query.contains("mutation ChatCreate") {
        assert_eq!(
            variables["input"],
            json!({
                "teamId":"test-team", "projectId":"mock-release", "title":"Check release", "priority":2,
            })
        );
        service.writes.fetch_add(1, Ordering::SeqCst);
        json!({"issueCreate":{"success":true,"issue":{"url":"https://linear.app/test/issue/TEST-2"}}})
    } else if query.contains("mutation ChatComment") {
        assert_eq!(
            variables["input"],
            json!({"issueId":"test-issue-id","body":"Ready for review."})
        );
        service.writes.fetch_add(1, Ordering::SeqCst);
        json!({"commentCreate":{"success":true,"comment":{"url":"https://linear.app/test/issue/TEST-1#comment"}}})
    } else {
        panic!("unexpected mock Linear operation");
    };
    Json(json!({"data":data}))
}

#[tokio::test]
async fn create_and_comment_apply_the_reviewed_payloads() {
    let fixture = Fixture::start().await;
    let owner = Operator([1; 32]);
    let tracker = fixture.snapshot.tracker.as_ref().unwrap();
    let create = tracker
        .chat_propose(ProposalInput::CreateIssue {
            team: "TEST".into(),
            project: None,
            title: "Check release".into(),
            description: None,
            priority: Some(2),
        })
        .await
        .unwrap();
    assert_eq!(create.preview.target, "Test Team / Release");
    let comment = tracker
        .chat_propose(ProposalInput::Comment {
            issue: "TEST-1".into(),
            body: "Ready for review.".into(),
        })
        .await
        .unwrap();
    let create = fixture.chat.save_proposal(owner, create).unwrap();
    let comment = fixture.chat.save_proposal(owner, comment).unwrap();
    assert_eq!(fixture.service.writes.load(Ordering::SeqCst), 0);
    assert_eq!(
        fixture
            .decide(owner, &create.id, true)
            .await
            .unwrap()
            .unwrap()
            .message,
        "Issue created in Linear."
    );
    assert_eq!(
        fixture
            .decide(owner, &comment.id, true)
            .await
            .unwrap()
            .unwrap()
            .message,
        "Comment posted in Linear."
    );
    assert_eq!(fixture.service.writes.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn answers_from_live_projects_and_labels() {
    let fixture = Fixture::start().await;
    let operator = Operator([1; 32]);
    let reply = fixture.ask(operator, "Progress?").await;
    assert_eq!(reply.answer, "Release is 50% complete.");
    assert_eq!(reply.sources[0].label, "Release");
    assert!(reply.proposal.is_none());
    assert_eq!(
        fixture.ask(operator, "Labels?").await.answer,
        "One label is symphony."
    );
    assert_eq!(fixture.service.writes.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn approvals_are_session_bound_and_single_use() {
    let fixture = Fixture::start().await;
    let owner = Operator([1; 32]);
    let proposal = fixture
        .ask(owner, "Move TEST-1 to Done.")
        .await
        .proposal
        .unwrap();
    assert_eq!(proposal.preview.changes[0].value, "Done");
    assert_eq!(fixture.service.writes.load(Ordering::SeqCst), 0);
    assert!(matches!(
        fixture.decide(Operator([2; 32]), &proposal.id, true).await,
        Err(ChatError::Conflict(_))
    ));
    assert_eq!(fixture.service.writes.load(Ordering::SeqCst), 0);
    let reply = fixture
        .decide(owner, &proposal.id, true)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reply.message, "Issue updated in Linear.");
    assert!(matches!(
        fixture.decide(owner, &proposal.id, true).await,
        Err(ChatError::Conflict(_))
    ));
    assert_eq!(fixture.service.writes.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn stale_and_dismissed_proposals_never_write() {
    let fixture = Fixture::start().await;
    let owner = Operator([1; 32]);
    let proposal = fixture
        .ask(owner, "Move TEST-1 to Done.")
        .await
        .proposal
        .unwrap();
    assert!(
        fixture
            .decide(owner, &proposal.id, false)
            .await
            .unwrap()
            .is_none()
    );
    assert!(matches!(
        fixture.decide(owner, &proposal.id, true).await,
        Err(ChatError::Conflict(_))
    ));
    let proposal = fixture
        .ask(owner, "Move TEST-1 to Done.")
        .await
        .proposal
        .unwrap();
    fixture.service.changed.store(true, Ordering::SeqCst);
    assert!(matches!(
        fixture.decide(owner, &proposal.id, true).await,
        Err(ChatError::Conflict(_))
    ));
    assert_eq!(fixture.service.writes.load(Ordering::SeqCst), 0);
}
