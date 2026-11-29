//! Builds the GraphQL queries `inspect-branches` makes and parses their responses.
//!
//! Inspecting is two steps: list the branches under a prefix with their tips, then compare each one to the
//! default branch, many per query with aliased fields. Like `graphql`, this only uses plain `std` / `serde`
//! types so it can be unit tested natively.

use crate::error::GithubError;
use crate::http::GraphqlError;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;

/// GitHub caps `first` at 100.
const PAGE_SIZE: usize = 100;

/// How many branches are compared per query, keeping each query well within GitHub's limits.
pub const BRANCHES_PER_QUERY: usize = 25;

const COMPARE_COMMITS: &str = "totalCount pageInfo { hasNextPage endCursor } nodes { author { email } }";

/// Where to list branches starting with `head_branch_prefix` from.
///
/// GitHub only lists refs under a prefix ending in `/`, & returns their names relative to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listing {
  /// The `refPrefix` to list, eg: `refs/heads/doup/`.
  pub ref_prefix: String,
  /// Prepended to every listed name to get the branch's full name, eg: `doup/`.
  name_prefix: String,
  /// What every full name must start with.
  head_branch_prefix: String,
}

impl Listing {
  pub fn new(head_branch_prefix: &str) -> Self {
    // eg: `doup/cargo-` is listed from `doup/`, then filtered.
    let name_prefix = head_branch_prefix.rfind('/').map_or("", |end| &head_branch_prefix[..=end]);
    Self {
      ref_prefix: format!("refs/heads/{name_prefix}"),
      name_prefix: name_prefix.to_string(),
      head_branch_prefix: head_branch_prefix.to_string(),
    }
  }

  /// The full name of the listed `name`, if it starts with the requested prefix.
  fn full_name(&self, name: &str) -> Option<String> {
    let full = format!("{}{name}", self.name_prefix);
    full.starts_with(&self.head_branch_prefix).then_some(full)
  }
}

/// A query for the default branch & one page of the branches under `listing`, with their tips.
pub fn heads_query(owner: &str, name: &str, listing: &Listing, cursor: Option<&str>) -> Value {
  let query = format!(
    "query($owner: String!, $name: String!, $refPrefix: String!, $cursor: String) {{
  repository(owner: $owner, name: $name) {{
    defaultBranchRef {{ name target {{ oid }} }}
    refs(refPrefix: $refPrefix, first: {PAGE_SIZE}, after: $cursor) {{
      pageInfo {{ hasNextPage endCursor }}
      nodes {{ name target {{ oid }} }}
    }}
  }}
}}"
  );
  let variables = json!({ "owner": owner, "name": name, "refPrefix": listing.ref_prefix, "cursor": cursor });
  json!({ "query": query, "variables": variables })
}

#[derive(Deserialize)]
struct Data<T> {
  repository: Option<T>,
}

#[derive(Deserialize)]
struct Target {
  oid: String,
}

#[derive(Deserialize)]
struct NamedRef {
  name: String,
  target: Target,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PageInfo {
  has_next_page: bool,
  end_cursor: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RefConnection {
  page_info: PageInfo,
  nodes: Vec<NamedRef>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HeadsRepository {
  default_branch_ref: Option<NamedRef>,
  refs: RefConnection,
}

/// One page of a [`heads_query`].
#[derive(Debug, PartialEq, Eq)]
pub struct HeadsPage {
  pub default_branch: String,
  pub default_tip: String,
  /// The full name & tip of each branch on the page that starts with the requested prefix.
  pub branches: Vec<(String, String)>,
  /// The cursor for the next page, if there is one.
  pub next_cursor: Option<String>,
}

/// Parses the `data` of a [`heads_query`].
pub fn parse_heads(data: Value, listing: &Listing) -> Result<HeadsPage, GithubError> {
  let data: Data<HeadsRepository> =
    serde_json::from_value(data).map_err(|source| GithubError::InvalidResponse { what: "branches", source })?;
  let repository = data.repository.ok_or(GithubError::RepositoryNotFound)?;
  let default = repository.default_branch_ref.ok_or(GithubError::NoDefaultBranch)?;
  let refs = repository.refs;
  Ok(HeadsPage {
    default_branch: default.name,
    default_tip: default.target.oid,
    branches: refs
      .nodes
      .into_iter()
      .filter_map(|node| Some((listing.full_name(&node.name)?, node.target.oid)))
      .collect(),
    next_cursor: refs.page_info.has_next_page.then_some(refs.page_info.end_cursor).flatten(),
  })
}

/// A query comparing each of `branches` to the default branch, see [`parse_compares`].
///
/// Each branch gets its own aliased `compare` field (`b0`, `b1`, ...), with the branch passed as a variable so
/// that it is never interpolated into the query.
pub fn compare_query(owner: &str, name: &str, branches: &[String]) -> Value {
  let params: String = (0..branches.len()).map(|i| format!(", $b{i}: String!")).collect();
  let fields: String = (0..branches.len())
    .map(|i| {
      format!(
        "\n      b{i}: compare(headRef: $b{i}) {{ behindBy headTarget {{ oid }} commits(first: {PAGE_SIZE}) {{ {COMPARE_COMMITS} }} }}"
      )
    })
    .collect();
  let query = format!(
    "query($owner: String!, $name: String!{params}) {{\n  repository(owner: $owner, name: $name) {{\n    defaultBranchRef {{ target {{ oid }}{fields}\n    }}\n  }}\n}}"
  );

  let mut variables = Map::new();
  variables.insert("owner".to_string(), json!(owner));
  variables.insert("name".to_string(), json!(name));
  for (i, branch) in branches.iter().enumerate() {
    variables.insert(format!("b{i}"), json!(branch));
  }
  json!({ "query": query, "variables": variables })
}

/// A query for the page of `branch`'s compared commits after `cursor`, see [`parse_commits`].
pub fn commits_query(owner: &str, name: &str, branch: &str, cursor: &str) -> Value {
  let query = format!(
    "query($owner: String!, $name: String!, $branch: String!, $cursor: String!) {{
  repository(owner: $owner, name: $name) {{
    defaultBranchRef {{
      compare(headRef: $branch) {{ commits(first: {PAGE_SIZE}, after: $cursor) {{ {COMPARE_COMMITS} }} }}
    }}
  }}
}}"
  );
  json!({ "query": query, "variables": { "owner": owner, "name": name, "branch": branch, "cursor": cursor } })
}

/// Whether `error` (from a [`compare_query`] or [`commits_query`]) only says a compared branch no longer exists.
pub fn is_gone_branch(error: &GraphqlError) -> bool {
  let compare_field = match error.path.as_slice() {
    [repository, default, field] if repository == "repository" && default == "defaultBranchRef" => field.as_str(),
    _ => None,
  };
  error.kind.as_deref() == Some("NOT_FOUND")
    && compare_field.is_some_and(|field| field == "compare" || field.strip_prefix('b').is_some_and(is_index))
}

fn is_index(text: &str) -> bool {
  !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit())
}

#[derive(Deserialize)]
struct Author {
  email: Option<String>,
}

#[derive(Deserialize)]
struct CommitNode {
  author: Option<Author>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CommitConnection {
  total_count: usize,
  page_info: PageInfo,
  nodes: Vec<CommitNode>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Comparison {
  behind_by: i64,
  head_target: Option<Target>,
  commits: CommitConnection,
}

/// What comparing a branch to the default branch found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
  /// The branch was deleted since it was listed.
  Gone,
  /// GitHub could not compare it, eg: its history is unrelated to the default branch's.
  Incomparable,
  Compared(Comparing),
}

/// A comparison, whose authors may need more pages of commits, see [`Comparing::add_page`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Comparing {
  /// The branch's tip when it was compared.
  pub tip: Option<String>,
  pub behind: bool,
  /// Every author seen so far, `None` once a commit without an author email is seen.
  authors: Option<BTreeSet<String>>,
  seen: usize,
  total: usize,
  /// The cursor for the next page of commits, if there is one.
  pub next_cursor: Option<String>,
}

impl Comparing {
  fn new(comparison: Comparison) -> Self {
    let mut comparing = Self {
      tip: comparison.head_target.map(|target| target.oid),
      behind: comparison.behind_by > 0,
      authors: Some(BTreeSet::new()),
      seen: 0,
      total: comparison.commits.total_count,
      next_cursor: None,
    };
    comparing.add(comparison.commits);
    comparing
  }

  fn add(&mut self, commits: CommitConnection) {
    self.seen += commits.nodes.len();
    for node in commits.nodes {
      match (node.author.and_then(|author| author.email), &mut self.authors) {
        (Some(email), Some(authors)) => {
          authors.insert(email);
        }
        // An unknown author could be anyone, so nobody can vouch for the branch.
        (None, authors) => *authors = None,
        (Some(_), None) => {}
      }
    }
    self.next_cursor = commits.page_info.has_next_page.then_some(commits.page_info.end_cursor).flatten();
  }

  /// Adds the page of commits from the `data` of a [`commits_query`], `false` when the branch is gone.
  pub fn add_page(&mut self, data: Value) -> Result<bool, GithubError> {
    #[derive(Deserialize)]
    struct CommitsComparison {
      commits: CommitConnection,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct DefaultRef {
      compare: Option<CommitsComparison>,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Repository {
      default_branch_ref: Option<DefaultRef>,
    }
    let data: Data<Repository> =
      serde_json::from_value(data).map_err(|source| GithubError::InvalidResponse { what: "comparison", source })?;
    let default = data.repository.ok_or(GithubError::RepositoryNotFound)?.default_branch_ref;
    let Some(comparison) = default.ok_or(GithubError::NoDefaultBranch)?.compare else {
      return Ok(false);
    };
    self.add(comparison.commits);
    Ok(true)
  }

  /// Every author, sorted & free of duplicates, or `None` when they can't all be known: a commit had no
  /// author email, or GitHub listed fewer commits than it counted.
  pub fn authors(self) -> Option<Vec<String>> {
    let complete = self.next_cursor.is_none() && self.seen >= self.total;
    self.authors.filter(|_| complete).map(|authors| authors.into_iter().collect())
  }
}

/// Parses the `data` of a [`compare_query`] for `count` branches, returning the default branch's tip they were
/// compared to & what was found for each branch, in the order they were asked for.
///
/// `gone` are the tolerated errors of the response, see [`is_gone_branch`].
pub fn parse_compares(data: Value, gone: &[GraphqlError], count: usize) -> Result<(String, Vec<Outcome>), GithubError> {
  let what = "comparisons";
  let data: Data<Map<String, Value>> =
    serde_json::from_value(data).map_err(|source| GithubError::InvalidResponse { what, source })?;
  let repository = data.repository.ok_or(GithubError::RepositoryNotFound)?;
  let mut default = match repository.get("defaultBranchRef") {
    Some(Value::Object(default)) => default.clone(),
    _ => return Err(GithubError::NoDefaultBranch),
  };
  let target: Target = serde_json::from_value(default.remove("target").unwrap_or_default())
    .map_err(|source| GithubError::InvalidResponse { what, source })?;

  let is_gone = |alias: &str| gone.iter().any(|err| err.path.last().and_then(Value::as_str) == Some(alias));
  let compared = (0..count)
    .map(|i| {
      let alias = format!("b{i}");
      match default.remove(&alias) {
        Some(Value::Null) | None if is_gone(&alias) => Ok(Outcome::Gone),
        Some(Value::Null) | None => Ok(Outcome::Incomparable),
        Some(value) => serde_json::from_value(value)
          .map(|comparison| Outcome::Compared(Comparing::new(comparison)))
          .map_err(|source| GithubError::InvalidResponse { what, source }),
      }
    })
    .collect::<Result<_, _>>()?;
  Ok((target.oid, compared))
}

#[cfg(test)]
mod tests {
  use super::*;

  fn not_found(alias: &str) -> GraphqlError {
    GraphqlError {
      message: format!("Could not resolve head ref '{alias}'."),
      kind: Some("NOT_FOUND".to_string()),
      path: vec![json!("repository"), json!("defaultBranchRef"), json!(alias)],
    }
  }

  fn comparison(behind_by: i64, emails: &[Option<&str>], total: usize, next: Option<&str>) -> Value {
    let nodes: Vec<Value> = emails.iter().map(|email| json!({ "author": { "email": email } })).collect();
    json!({
      "behindBy": behind_by,
      "headTarget": { "oid": "tip" },
      "commits": {
        "totalCount": total,
        "pageInfo": { "hasNextPage": next.is_some(), "endCursor": next },
        "nodes": nodes,
      },
    })
  }

  fn compared(value: Value) -> Comparing {
    Comparing::new(serde_json::from_value(value).unwrap())
  }

  #[test]
  fn branches_are_listed_from_the_closest_directory() {
    let listing = Listing::new("doup/");
    assert_eq!(listing.ref_prefix, "refs/heads/doup/");
    assert_eq!(listing.full_name("cargo/x").as_deref(), Some("doup/cargo/x"));

    let listing = Listing::new("doup/cargo-");
    assert_eq!(listing.ref_prefix, "refs/heads/doup/");
    assert_eq!(listing.full_name("cargo-x").as_deref(), Some("doup/cargo-x"));
    assert_eq!(listing.full_name("npm-x"), None);

    let listing = Listing::new("doup");
    assert_eq!(listing.ref_prefix, "refs/heads/");
    assert_eq!(listing.full_name("doup/x").as_deref(), Some("doup/x"));
    assert_eq!(listing.full_name("main"), None);
  }

  #[test]
  fn the_heads_query_passes_everything_as_variables() {
    let query = heads_query("acme", "foo", &Listing::new("doup/"), Some("abc"));
    let variables = json!({ "owner": "acme", "name": "foo", "refPrefix": "refs/heads/doup/", "cursor": "abc" });
    assert_eq!(query["variables"], variables);
    assert!(query["query"].as_str().unwrap().contains("refs(refPrefix: $refPrefix"));
  }

  #[test]
  fn heads_are_parsed_with_full_names() {
    let data = json!({ "repository": {
      "defaultBranchRef": { "name": "main", "target": { "oid": "d" } },
      "refs": {
        "pageInfo": { "hasNextPage": true, "endCursor": "next" },
        "nodes": [{ "name": "cargo/a", "target": { "oid": "1" } }, { "name": "cargo/b", "target": { "oid": "2" } }],
      },
    }});
    let page = parse_heads(data, &Listing::new("doup/")).unwrap();
    let branches = vec![("doup/cargo/a".to_string(), "1".to_string()), ("doup/cargo/b".to_string(), "2".to_string())];
    let expected = HeadsPage {
      default_branch: "main".to_string(),
      default_tip: "d".to_string(),
      branches,
      next_cursor: Some("next".to_string()),
    };
    assert_eq!(page, expected);
  }

  #[test]
  fn an_empty_or_missing_repository_is_an_error() {
    let refs = json!({ "pageInfo": { "hasNextPage": false, "endCursor": null }, "nodes": [] });
    let listing = Listing::new("doup/");
    let err = parse_heads(json!({ "repository": { "defaultBranchRef": null, "refs": refs } }), &listing).unwrap_err();
    assert!(matches!(err, GithubError::NoDefaultBranch), "{err}");
    let err = parse_heads(json!({ "repository": null }), &listing).unwrap_err();
    assert!(matches!(err, GithubError::RepositoryNotFound), "{err}");
  }

  #[test]
  fn the_compare_query_has_an_alias_per_branch() {
    let branches = vec!["doup/a\"b".to_string(), "doup/c".to_string()];
    let query = compare_query("acme", "foo", &branches);
    let text = query["query"].as_str().unwrap();
    assert!(text.contains("$b0: String!, $b1: String!"), "{text}");
    assert!(text.contains("b0: compare(headRef: $b0)"), "{text}");
    assert!(text.contains("b1: compare(headRef: $b1)"), "{text}");
    assert!(!text.contains("doup/"), "branches must not be interpolated: {text}");
    assert_eq!(query["variables"]["b0"], "doup/a\"b");
  }

  #[test]
  fn only_a_missing_compared_branch_is_tolerated() {
    assert!(is_gone_branch(&not_found("b3")));
    let mut paged = not_found("compare");
    assert!(is_gone_branch(&paged));
    paged.path.insert(0, json!("x"));
    assert!(!is_gone_branch(&paged));
    let mut other = not_found("b3");
    other.kind = Some("FORBIDDEN".to_string());
    assert!(!is_gone_branch(&other));
    assert!(!is_gone_branch(&not_found("bx")));
  }

  #[test]
  fn comparisons_are_parsed_in_branch_order() {
    let data = json!({ "repository": { "defaultBranchRef": {
      "target": { "oid": "d" },
      "b0": comparison(0, &[Some("z@x"), Some("a@x"), Some("z@x")], 3, None),
      "b1": null,
      "b2": null,
      "b3": comparison(2, &[], 0, None),
    }}});
    let (default_tip, compared) = parse_compares(data, &[not_found("b1")], 4).unwrap();
    assert_eq!(default_tip, "d");
    assert_eq!(compared[1], Outcome::Gone);
    assert_eq!(compared[2], Outcome::Incomparable);
    let [Outcome::Compared(b0), Outcome::Compared(b3)] = [compared[0].clone(), compared[3].clone()] else {
      panic!("{compared:?}");
    };
    assert_eq!((b0.tip.as_deref(), b0.behind), (Some("tip"), false));
    assert_eq!(b0.authors().unwrap(), ["a@x", "z@x"]);
    assert!(b3.behind);
    assert_eq!(b3.authors().unwrap(), Vec::<String>::new());
  }

  #[test]
  fn authors_are_only_known_once_every_commit_is_seen() {
    let mut comparing = compared(comparison(0, &[Some("a@x")], 2, Some("c1")));
    assert_eq!(comparing.next_cursor.as_deref(), Some("c1"));
    assert_eq!(comparing.clone().authors(), None, "a page is still to come");

    let page = json!({ "repository": { "defaultBranchRef": { "compare": {
      "commits": { "totalCount": 2, "pageInfo": { "hasNextPage": false, "endCursor": null }, "nodes": [{ "author": { "email": "b@x" } }] },
    }}}});
    assert!(comparing.add_page(page).unwrap());
    assert_eq!(comparing.authors().unwrap(), ["a@x", "b@x"]);

    // GitHub stopped listing before every counted commit was seen.
    assert_eq!(compared(comparison(0, &[Some("a@x")], 300, None)).authors(), None);
    // A commit without an author email could be anyone's.
    assert_eq!(compared(comparison(0, &[Some("a@x"), None], 2, None)).authors(), None);
  }

  #[test]
  fn a_branch_gone_while_paging_is_reported() {
    let mut comparing = compared(comparison(0, &[Some("a@x")], 2, Some("c1")));
    let page = json!({ "repository": { "defaultBranchRef": { "compare": null } } });
    assert!(!comparing.add_page(page).unwrap());
  }
}
