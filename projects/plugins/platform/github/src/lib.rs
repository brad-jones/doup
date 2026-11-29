// Generated code, the canonical ABI flattens `create-pr(head-branch, content)` into more than 7 core wasm params.
#[allow(clippy::too_many_arguments)]
mod bindings {
  wit_bindgen::generate!({
    world: "platform",
    path: "../../wit",
    default_bindings_module: "crate::bindings",
  });
}

use bindings::*;
use branches::{Comparing, Outcome};
use error::GithubError;

mod branches;
mod config;
mod error;
mod graphql;
mod http;
mod rest;
mod version;

struct DoupPlatformPluginGithub;

impl Guest for DoupPlatformPluginGithub {
  fn configure(config: String) -> Result<(), GuestError> {
    Ok(config::init(&config)?)
  }

  async fn create_pr(head_branch: String, content: PullRequestContent) -> Result<PullRequest, GuestError> {
    let (owner, name) = config::get()?.owner_and_name();
    let request = rest::create_pr_request(&head_branch, &content)?;
    let response = http::rest(http::Method::Post, &format!("/repos/{owner}/{name}/pulls"), &request).await?;
    Ok(rest::parse_pr(response)?)
  }

  async fn update_pr(number: i64, content: PullRequestContent) -> Result<PullRequest, GuestError> {
    if number <= 0 {
      return Err(GithubError::InvalidPrNumber(number).into());
    }
    let (owner, name) = config::get()?.owner_and_name();
    let request = rest::update_pr_request(&content)?;
    let response = http::rest(http::Method::Patch, &format!("/repos/{owner}/{name}/pulls/{number}"), &request).await?;
    Ok(rest::parse_pr(response)?)
  }

  async fn close_pr(number: i64, comment: Option<String>) -> Result<PullRequest, GuestError> {
    if number <= 0 {
      return Err(GithubError::InvalidPrNumber(number).into());
    }
    let (owner, name) = config::get()?.owner_and_name();
    // Pull requests are issues as far as comments go, there is no pulls endpoint for a plain comment.
    if let Some(request) = comment.as_deref().and_then(rest::comment_request) {
      http::rest(http::Method::Post, &format!("/repos/{owner}/{name}/issues/{number}/comments"), &request).await?;
    }
    let request = rest::close_pr_request();
    let response = http::rest(http::Method::Patch, &format!("/repos/{owner}/{name}/pulls/{number}"), &request).await?;
    Ok(rest::parse_pr(response)?)
  }

  async fn list_open_prs(head_branch_prefix: String) -> Result<Vec<PullRequest>, GuestError> {
    let (owner, name) = config::get()?.owner_and_name();
    let mut pull_requests = Vec::new();
    let mut cursor = None;
    loop {
      let data = http::graphql(&graphql::open_prs_query(owner, name, cursor.as_deref())).await?;
      let page = graphql::parse_open_prs(data, &head_branch_prefix)?;
      pull_requests.extend(page.pull_requests);
      match page.next_cursor {
        Some(next) => cursor = Some(next),
        None => return Ok(pull_requests),
      }
    }
  }

  async fn list_closed_prs(mut head_branches: Vec<String>) -> Result<Vec<PullRequest>, GuestError> {
    let (owner, name) = config::get()?.owner_and_name();
    head_branches.sort_unstable();
    head_branches.dedup();

    let mut pull_requests = Vec::new();
    for branches in head_branches.chunks(graphql::BRANCHES_PER_QUERY) {
      let data = http::graphql(&graphql::closed_prs_query(owner, name, branches)).await?;
      pull_requests.extend(graphql::parse_closed_prs(data)?);
    }
    Ok(pull_requests)
  }

  async fn inspect_branches(head_branch_prefix: String) -> Result<RemoteBranches, GuestError> {
    let (owner, name) = config::get()?.owner_and_name();
    let listing = branches::Listing::new(&head_branch_prefix);
    let mut listed = Vec::new();
    let mut cursor = None;
    let (default_branch, listed_default_tip) = loop {
      let data = http::graphql(&branches::heads_query(owner, name, &listing, cursor.as_deref())).await?;
      let page = branches::parse_heads(data, &listing)?;
      listed.extend(page.branches);
      match page.next_cursor {
        Some(next) => cursor = Some(next),
        None => break (page.default_branch, page.default_tip),
      }
    };

    let mut default_tip = None;
    let mut inspected = Vec::with_capacity(listed.len());
    for chunk in listed.chunks(branches::BRANCHES_PER_QUERY) {
      let names: Vec<String> = chunk.iter().map(|(branch, _)| branch.clone()).collect();
      let query = branches::compare_query(owner, name, &names);
      let (data, gone) = http::graphql_with(&query, branches::is_gone_branch).await?;
      let (compared_to, compared) = branches::parse_compares(data, &gone, names.len())?;
      // The branches were compared to this tip, which may be newer than the listed one.
      default_tip.get_or_insert(compared_to);
      for ((branch, listed_tip), compared) in chunk.iter().zip(compared) {
        let (tip, comparison) = match compared {
          Outcome::Gone => continue,
          Outcome::Incomparable => (listed_tip.clone(), None),
          Outcome::Compared(comparing) => match all_commits(owner, name, branch, comparing).await? {
            None => continue,
            Some(comparing) => {
              let tip = comparing.tip.clone().unwrap_or_else(|| listed_tip.clone());
              let behind = comparing.behind;
              (tip, comparing.authors().map(|authors| BranchComparison { authors, behind }))
            }
          },
        };
        inspected.push(RemoteBranch { name: branch.clone(), tip, comparison });
      }
    }
    Ok(RemoteBranches { default_branch, default_tip: default_tip.unwrap_or(listed_default_tip), branches: inspected })
  }
}

/// Fetches the rest of `branch`'s compared commits, `None` when the branch was deleted meanwhile.
async fn all_commits(
  owner: &str,
  name: &str,
  branch: &str,
  mut comparing: Comparing,
) -> Result<Option<Comparing>, GithubError> {
  while let Some(cursor) = comparing.next_cursor.clone() {
    let query = branches::commits_query(owner, name, branch, &cursor);
    let (data, _) = http::graphql_with(&query, branches::is_gone_branch).await?;
    if !comparing.add_page(data)? {
      return Ok(None);
    }
  }
  Ok(Some(comparing))
}

export!(DoupPlatformPluginGithub);
