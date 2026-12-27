use super::{create_pr, handle_opened_pr};
use crate::fs_utils::Utf8TempDir;
use crate::git::forge::Remote;
use crate::{GitClient, GitForge, GitLab, Pr};
use git_cmd::Repo;
use secrecy::SecretString;
use serde_json::json;
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path},
};

/// A branch can move between GitLab's initial refusal and its acceptance.
#[tokio::test]
async fn gitlab_mr_rejects_a_different_commit_before_labeling() {
    reject_moved_branch(true).await;
}

/// Even the first POST can return a stale tip. A later run could already
/// have updated the MR by the time an unconditional close reaches GitLab.
#[tokio::test]
async fn gitlab_mr_rejects_a_different_commit_without_closing_the_request() {
    reject_moved_branch(false).await;
}

async fn reject_moved_branch(pending_first: bool) {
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
    if pending_first {
        Mock::given(method("POST"))
            .and(path(endpoint))
            .respond_with(ResponseTemplate::new(400).set_body_json(json!({
                "message": { "source_branch": ["does not exist"] }
            })))
            .up_to_n_times(1)
            .expect(1)
            .mount(&server)
            .await;
    }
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
    let client = gitlab_client(&server);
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
    assert_eq!(
        server.received_requests().await.unwrap().len(),
        1 + usize::from(pending_first)
    );
}

fn gitlab_client(server: &MockServer) -> GitClient {
    GitClient::new(GitForge::Gitlab(GitLab {
        remote: Remote {
            owner: "group".into(),
            repo: "repo".into(),
            token: SecretString::from("token"),
            base_url: format!("{}/api/v4/projects/group%2Frepo", server.uri())
                .parse()
                .unwrap(),
        },
    }))
    .unwrap()
}

/// After a process exit there is no create response. The next run discovers
/// the open request and pushes its fresh plan before reporting success.
#[tokio::test]
async fn gitlab_mr_restart_updates_the_existing_request_without_another_post() {
    let dir = Utf8TempDir::new().unwrap();
    let repo = Repo::init(dir.path());
    let remote = Utf8TempDir::new().unwrap();
    git_cmd::git_in_dir(remote.path(), &["init", "--bare"]).unwrap();
    repo.git(&["remote", "add", "origin", remote.path().as_str()])
        .unwrap();
    repo.push(repo.original_branch()).unwrap();
    let branch = "release-previous";
    repo.checkout_new_branch(branch).unwrap();
    fs_err::write(dir.path().join("README.md"), "interrupted plan").unwrap();
    repo.add_all_and_commit("release").unwrap();
    repo.push(branch).unwrap();
    let previous = repo.current_commit_hash().unwrap();
    repo.checkout(repo.original_branch()).unwrap();
    fs_err::write(dir.path().join("README.md"), "current plan").unwrap();

    let server = MockServer::start().await;
    let endpoint = "/api/v4/projects/group%2Frepo/merge_requests";
    Mock::given(method("GET"))
        .and(path(endpoint))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([{
            "author": {"id": 1, "username": "bot"}, "iid": 7,
            "web_url": "https://gitlab.example.com/group/repo/-/merge_requests/7",
            "sha": previous, "source_branch": branch,
            "title": "release", "description": "release", "labels": []
        }])))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{endpoint}/7/commits")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([{"id":previous}])))
        .expect(1)
        .mount(&server)
        .await;
    let client = gitlab_client(&server);
    let opened = client.opened_prs("release-").await.unwrap();
    let pr = Pr {
        branch: "release-new".into(),
        base_branch: repo.original_branch().into(),
        title: "release".into(),
        body: "release".into(),
        draft: false,
        labels: vec![],
    };
    let result = handle_opened_pr(&client, &opened[0], &repo, &pr, "release-")
        .await
        .unwrap();
    assert_eq!(result.number, opened[0].number);
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
    assert_eq!(
        git_cmd::git_in_dir(remote.path(), &["show", "release-previous:README.md"]).unwrap(),
        "current plan"
    );
}
