use super::{gitlab_client, gitlab_mr_response, release_mr};
use serde_json::json;
use std::time::Duration;
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path, query_param},
};

const MRS: &str = "/api/v4/projects/group%2Frepo/merge_requests";

fn opened_mr() -> serde_json::Value {
    let mut mr = gitlab_mr_response();
    mr["target_branch"] = json!(release_mr().base_branch);
    mr["source_project_id"] = json!(14);
    mr["target_project_id"] = json!(14);
    mr["draft"] = json!(false);
    mr
}

async fn lost_response(status: u16, candidates: serde_json::Value) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(MRS))
        .respond_with(ResponseTemplate::new(400).set_body_json(json!({
            "message": { "source_branch": ["does not exist"] }
        })))
        .up_to_n_times(1)
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(MRS))
        .respond_with(ResponseTemplate::new(status).set_body_string("{"))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(MRS))
        .and(query_param("state", "opened"))
        .and(query_param("scope", "created_by_me"))
        .and(query_param("source_branch", release_mr().branch))
        .and(query_param("target_branch", release_mr().base_branch))
        .respond_with(ResponseTemplate::new(200).set_body_json(candidates))
        .expect(1)
        .mount(&server)
        .await;
    server
}

/// A lost success body or a proxy error must trigger a read, never another POST.
#[tokio::test]
async fn gitlab_mr_recovers_the_exact_release_after_an_unknown_outcome() {
    for status in [201, 502] {
        let candidate = opened_mr();
        let server = lost_response(status, json!([candidate])).await;
        let mr = gitlab_client(&server)
            .open_pr_waiting_for_branch(&release_mr(), &[Duration::ZERO], Some("abc"))
            .await
            .unwrap();
        assert_eq!(json!(mr.number), candidate["iid"]);
        assert_eq!(mr.head.sha, "abc");
        assert_eq!(server.received_requests().await.unwrap().len(), 3);
    }
}

/// A confirmed creation still applies configured labels to the new MR.
#[tokio::test]
async fn gitlab_mr_labels_a_confirmed_create() {
    let server = MockServer::start().await;
    let candidate = gitlab_mr_response();
    Mock::given(method("POST"))
        .and(path(MRS))
        .respond_with(ResponseTemplate::new(201).set_body_json(&candidate))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .and(path(format!("{MRS}/{}", candidate["iid"])))
        .and(wiremock::matchers::body_json(
            json!({"add_labels":"release"}),
        ))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;
    let mut pr = release_mr();
    pr.labels.push("release".into());
    let mr = gitlab_client(&server)
        .open_pr_waiting_for_branch(&pr, &[], Some("abc"))
        .await
        .unwrap();
    assert_eq!(mr.head.sha, "abc");
}

/// A lost create response must not authorize a label write after the
/// recovered request has advanced to another commit.
#[tokio::test]
async fn gitlab_mr_recovery_does_not_label_a_moved_head() {
    let candidate = opened_mr();
    let server = lost_response(502, json!([candidate])).await;
    let mut moved = candidate.clone();
    moved["sha"] = json!("def");
    Mock::given(method("PUT"))
        .and(path(format!("{MRS}/{}", candidate["iid"])))
        .respond_with(ResponseTemplate::new(200).set_body_json(moved))
        .expect(0)
        .mount(&server)
        .await;
    let mut pr = release_mr();
    pr.labels.push("release".into());
    let error = gitlab_client(&server)
        .open_pr_waiting_for_branch(&pr, &[Duration::ZERO], Some("abc"))
        .await
        .unwrap_err();
    let message = format!("{error:#}");
    assert!(
        message.contains(candidate["web_url"].as_str().unwrap()),
        "{message}"
    );
    assert!(message.contains("missing labels"), "{message}");
}

/// Extra labels from other users do not require a write on recovery.
#[tokio::test]
async fn gitlab_mr_recovery_accepts_existing_labels_without_writing() {
    let mut candidate = opened_mr();
    candidate["labels"] = json!(["team", "release"]);
    let server = lost_response(201, json!([candidate])).await;
    let mut pr = release_mr();
    pr.labels.push("release".into());
    let mr = gitlab_client(&server)
        .open_pr_waiting_for_branch(&pr, &[Duration::ZERO], Some("abc"))
        .await
        .unwrap();
    assert_eq!(mr.head.sha, "abc");
    assert_eq!(server.received_requests().await.unwrap().len(), 3);
}

/// A custom template can add padding. Send and recover the same canonical title.
#[tokio::test]
async fn gitlab_mr_normalizes_the_title_before_create_and_recovery() {
    let candidate = opened_mr();
    let server = lost_response(201, json!([candidate])).await;
    let mut pr = release_mr();
    pr.title = format!("  {}  ", pr.title);
    let result = gitlab_client(&server)
        .open_pr_waiting_for_branch(&pr, &[Duration::ZERO], Some("abc"))
        .await;
    let requests = server.received_requests().await.unwrap();
    for request in &requests[..2] {
        assert_eq!(
            request.body_json::<serde_json::Value>().unwrap()["title"],
            candidate["title"]
        );
    }
    assert_eq!(result.unwrap().title, release_mr().title);
}

/// A lookup cannot establish ownership of a different tip or a fork's request.
#[tokio::test]
async fn gitlab_mr_leaves_uncertain_matches_untouched() {
    let mut moved = opened_mr();
    moved["sha"] = json!("def");
    let mut fork = opened_mr();
    fork["source_project_id"] = json!(52);
    for candidates in [
        json!([]),
        json!([moved]),
        json!([fork]),
        json!([opened_mr(), opened_mr()]),
    ] {
        let server = lost_response(201, candidates).await;
        let error = gitlab_client(&server)
            .open_pr_waiting_for_branch(&release_mr(), &[Duration::ZERO], Some("abc"))
            .await
            .unwrap_err();
        let message = format!("{error:#}");
        assert!(message.contains(&release_mr().branch), "{message}");
        assert!(message.contains("abc"), "{message}");
        assert_eq!(server.received_requests().await.unwrap().len(), 3);
    }
}
