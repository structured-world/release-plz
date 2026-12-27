use super::create_pr;
use crate::fs_utils::Utf8TempDir;
use crate::git::forge::Remote;
use crate::{GitClient, GitForge, GitLab, Pr};
use git_cmd::Repo;
use secrecy::SecretString;
use serde_json::json;
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{body_json, method, path},
};

/// A branch can move between GitLab's initial refusal and its acceptance.
#[tokio::test]
async fn gitlab_mr_rejects_a_different_commit_before_labeling() {
    let message = reject_moved_branch(200).await;
    assert!(message.contains("closed"), "{message}");
}

/// A failed close must identify the request that still needs attention.
#[tokio::test]
async fn gitlab_mr_reports_when_the_rejected_request_cannot_be_closed() {
    let message = reject_moved_branch(403).await;
    assert!(message.contains("cannot close"), "{message}");
    assert!(message.contains("403"), "{message}");
}

async fn reject_moved_branch(close_status: u16) -> String {
    let dir = Utf8TempDir::new().unwrap();
    let repo = Repo::init(dir.path());
    let remote = Utf8TempDir::new().unwrap();
    git_cmd::git_in_dir(remote.path(), &["init", "--bare"]).unwrap();
    repo.git(&["remote", "add", "origin", remote.path().as_str()])
        .unwrap();
    let previous = repo.current_commit_hash().unwrap();
    fs_err::write(dir.path().join("README.md"), "new release").unwrap();
    let server = MockServer::start().await;
    let endpoint = "/api/v4/projects/group%2Frepo/merge_requests";
    Mock::given(method("POST"))
        .and(path(endpoint))
        .respond_with(ResponseTemplate::new(400).set_body_json(json!({
            "message": { "source_branch": ["does not exist"] }
        })))
        .up_to_n_times(1)
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(endpoint))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "author": {"id": 1, "username": "bot"}, "iid": 7,
            "web_url": "https://gitlab.example.com/group/repo/-/merge_requests/7",
            "sha": previous, "source_branch": "release-branch",
            "title": "release", "description": "release", "labels": []
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .and(path(format!("{endpoint}/7")))
        .and(body_json(json!({"state_event": "close"})))
        .respond_with(ResponseTemplate::new(close_status))
        .expect(1)
        .mount(&server)
        .await;
    let client = GitClient::new(GitForge::Gitlab(GitLab {
        remote: Remote {
            owner: "group".into(),
            repo: "repo".into(),
            token: SecretString::from("token"),
            base_url: format!("{}/api/v4/projects/group%2Frepo", server.uri())
                .parse()
                .unwrap(),
        },
    }))
    .unwrap();
    let pr = Pr {
        branch: "release-branch".into(),
        base_branch: "main".into(),
        title: "release".into(),
        body: "release".into(),
        draft: false,
        labels: vec!["release".into()],
    };
    let error = create_pr(&client, &repo, &pr).await.unwrap_err();
    let message = format!("{error:#}");
    assert!(
        message.contains(&repo.current_commit_hash().unwrap()),
        "{message}"
    );
    assert!(message.contains(&previous), "{message}");
    assert!(message.contains("/merge_requests/7"), "{message}");
    assert_eq!(server.received_requests().await.unwrap().len(), 3);
    message
}
