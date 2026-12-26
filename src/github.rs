//! Fetches commit data through the `gh` CLI, so the app never handles a token.

use std::collections::HashSet;
use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use serde_json::Value;

/// How many commits the menu shows (the latest one plus the recent list).
const SHOWN: usize = 9;
/// How many recently pushed branches to look through.
const BRANCHES: usize = 10;
const TIMEOUT: Duration = Duration::from_secs(30);

pub struct Snapshot {
    pub login: String,
    pub commits: Vec<Commit>,
    pub activity: Activity,
}

#[derive(Default)]
pub struct Commit {
    pub sha: String,
    pub repo: String,
    pub branch: Option<String>,
    pub url: String,
    pub message: String,
    pub date: DateTime<Utc>,
    pub details: Option<Details>,
}

pub struct Details {
    pub additions: u64,
    pub deletions: u64,
    pub files: Option<u64>,
    /// GitHub's rollup state: SUCCESS, FAILURE, ERROR, PENDING or EXPECTED.
    pub checks: Option<String>,
    /// Number of the pull request this commit belongs to.
    pub pull_request: Option<u64>,
}

/// One year of contributions, oldest week first.
pub struct Activity {
    pub year_total: u64,
    pub weeks: Vec<Vec<Day>>,
}

pub struct Day {
    pub weekday: u8,
    pub count: u64,
    /// 0 (none) to 4 (busiest quartile).
    pub level: u8,
}

impl Commit {
    pub fn headline(&self) -> &str {
        self.message.lines().next().unwrap_or("")
    }

    pub fn short_sha(&self) -> &str {
        self.sha.get(..7).unwrap_or(&self.sha)
    }
}

impl Activity {
    fn days_newest_first(&self) -> impl Iterator<Item = &Day> {
        self.weeks.iter().flatten().rev()
    }

    pub fn today(&self) -> u64 {
        self.days_newest_first().next().map_or(0, |d| d.count)
    }

    pub fn last_7_days(&self) -> u64 {
        self.days_newest_first().take(7).map(|d| d.count).sum()
    }

    /// Consecutive active days. An empty today doesn't break the streak yet.
    pub fn streak(&self) -> usize {
        let skip = usize::from(self.today() == 0);
        self.days_newest_first().skip(skip).take_while(|d| d.count > 0).count()
    }
}

pub fn fetch() -> Result<Snapshot, String> {
    let viewer = graphql(
        "{ viewer { id login contributionsCollection { contributionCalendar {
            totalContributions
            weeks { contributionDays { weekday contributionCount contributionLevel } }
        } } } }",
    )?;
    let viewer = &viewer["viewer"];
    let login = text(&viewer["login"]);
    let id = text(&viewer["id"]);
    if login.is_empty() {
        return Err("GitHub returned no account information".into());
    }

    // Search reaches back through all history but only sees default branches and
    // lags a little. Recently pushed branches cover both of those gaps.
    let (searched, pushed) = thread::scope(|s| {
        let searched = s.spawn(|| search_commits(&login));
        let pushed = s.spawn(|| branch_commits(&login, &id));
        (searched.join().unwrap(), pushed.join().unwrap())
    });
    let mut commits = match (searched, pushed) {
        (Ok(mut a), Ok(b)) => {
            a.extend(b);
            a
        }
        (Ok(a), Err(_)) | (Err(_), Ok(a)) => a,
        (Err(e), Err(_)) => return Err(e),
    };

    let mut seen = HashSet::new();
    commits.retain(|c| seen.insert(c.sha.clone()));
    commits.sort_by_key(|c| std::cmp::Reverse(c.date));
    commits.truncate(SHOWN);
    // Details are a bonus: still show the commits if this request fails.
    let _ = add_details(&mut commits);

    Ok(Snapshot { login, commits, activity: parse_activity(viewer) })
}

fn search_commits(login: &str) -> Result<Vec<Commit>, String> {
    let found = rest(&format!(
        "search/commits?q=author:{login}&sort=committer-date&order=desc&per_page=20"
    ))?;
    Ok(array(&found["items"])
        .map(|item| Commit {
            sha: text(&item["sha"]),
            repo: text(&item["repository"]["full_name"]),
            url: text(&item["html_url"]),
            message: text(&item["commit"]["message"]),
            date: date(&item["commit"]["committer"]["date"]),
            ..Default::default()
        })
        .collect())
}

fn branch_commits(login: &str, id: &str) -> Result<Vec<Commit>, String> {
    let events = rest(&format!("users/{login}/events?per_page=100"))?;
    let branches = pushed_branches(&events);
    if branches.is_empty() {
        return Ok(vec![]);
    }

    let mut query = String::from("{");
    for (i, (repo, branch)) in branches.iter().enumerate() {
        let (owner, name) = repo.split_once('/').unwrap_or_default();
        query += &format!(
            "b{i}: repository(owner: {}, name: {}) {{
                defaultBranchRef {{ name }}
                ref(qualifiedName: {}) {{ target {{ ... on Commit {{
                    history(first: {SHOWN}, author: {{ id: {} }}) {{
                        nodes {{ oid url message committedDate }}
                    }}
                }} }} }}
            }}\n",
            quote(owner),
            quote(name),
            quote(&format!("refs/heads/{branch}")),
            quote(id),
        );
    }
    query.push('}');
    let data = graphql(&query)?;

    let mut commits = vec![];
    for (i, (repo, branch)) in branches.iter().enumerate() {
        let found = &data[format!("b{i}")];
        let is_default = found["defaultBranchRef"]["name"] == branch.as_str();
        for node in array(&found["ref"]["target"]["history"]["nodes"]) {
            let commit = Commit {
                sha: text(&node["oid"]),
                repo: repo.clone(),
                branch: Some(branch.clone()),
                url: text(&node["url"]),
                message: text(&node["message"]),
                date: date(&node["committedDate"]),
                details: None,
            };
            commits.push((!is_default, commit));
        }
    }
    // Default branches first, so a merged commit isn't labelled with the feature
    // branch it also happens to be on.
    commits.sort_by_key(|(not_default, _)| *not_default);
    Ok(commits.into_iter().map(|(_, c)| c).collect())
}

/// Distinct (repo, branch) pairs, most recently pushed first.
fn pushed_branches(events: &Value) -> Vec<(String, String)> {
    let mut events: Vec<&Value> = array(events)
        .filter(|e| {
            e["type"] == "PushEvent"
                || (e["type"] == "CreateEvent" && e["payload"]["ref_type"] == "branch")
        })
        .collect();
    // The API doesn't return these strictly in order.
    events.sort_by_key(|e| std::cmp::Reverse(date(&e["created_at"])));

    let mut branches = vec![];
    for event in events {
        let git_ref = text(&event["payload"]["ref"]);
        if git_ref.starts_with("refs/tags/") {
            continue;
        }
        let branch = git_ref.strip_prefix("refs/heads/").unwrap_or(&git_ref).to_owned();
        let pair = (text(&event["repo"]["name"]), branch);
        if !pair.1.is_empty() && !branches.contains(&pair) {
            branches.push(pair);
        }
        if branches.len() == BRANCHES {
            break;
        }
    }
    branches
}

fn add_details(commits: &mut [Commit]) -> Result<(), String> {
    if commits.is_empty() {
        return Ok(());
    }
    let mut query = String::from("{");
    for (i, commit) in commits.iter().enumerate() {
        let (owner, name) = commit.repo.split_once('/').unwrap_or_default();
        query += &format!(
            "c{i}: repository(owner: {}, name: {}) {{
                defaultBranchRef {{ name }}
                object(oid: {}) {{ ... on Commit {{
                    additions deletions changedFilesIfAvailable
                    statusCheckRollup {{ state }}
                    associatedPullRequests(first: 1) {{ nodes {{ number }} }}
                }} }}
            }}\n",
            quote(owner),
            quote(name),
            quote(&commit.sha),
        );
    }
    query.push('}');
    let data = graphql(&query)?;

    for (i, commit) in commits.iter_mut().enumerate() {
        let repo = &data[format!("c{i}")];
        // A commit without a branch came from search, which only sees the default one.
        if commit.branch.is_none() {
            commit.branch = repo["defaultBranchRef"]["name"].as_str().map(Into::into);
        }
        let object = &repo["object"];
        if object.is_null() {
            continue;
        }
        commit.details = Some(Details {
            additions: object["additions"].as_u64().unwrap_or(0),
            deletions: object["deletions"].as_u64().unwrap_or(0),
            files: object["changedFilesIfAvailable"].as_u64(),
            checks: object["statusCheckRollup"]["state"].as_str().map(Into::into),
            pull_request: object["associatedPullRequests"]["nodes"][0]["number"].as_u64(),
        });
    }
    Ok(())
}

fn parse_activity(viewer: &Value) -> Activity {
    let calendar = &viewer["contributionsCollection"]["contributionCalendar"];
    let day = |d: &Value| Day {
        weekday: d["weekday"].as_u64().unwrap_or(0).min(6) as u8,
        count: d["contributionCount"].as_u64().unwrap_or(0),
        level: match d["contributionLevel"].as_str() {
            Some("FIRST_QUARTILE") => 1,
            Some("SECOND_QUARTILE") => 2,
            Some("THIRD_QUARTILE") => 3,
            Some("FOURTH_QUARTILE") => 4,
            _ => 0,
        },
    };
    Activity {
        year_total: calendar["totalContributions"].as_u64().unwrap_or(0),
        weeks: array(&calendar["weeks"])
            .map(|week| array(&week["contributionDays"]).map(day).collect())
            .collect(),
    }
}

// --- JSON helpers ---

fn array(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_owned()
}

fn date(value: &Value) -> DateTime<Utc> {
    value
        .as_str()
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|d| d.to_utc())
        .unwrap_or_default()
}

/// JSON string syntax is also valid GraphQL string syntax.
fn quote(s: &str) -> String {
    Value::from(s).to_string()
}

// --- gh ---

fn rest(path: &str) -> Result<Value, String> {
    gh(&["api", path])
}

fn graphql(query: &str) -> Result<Value, String> {
    let mut reply = gh(&["api", "graphql", "-f", &format!("query={query}")])?;
    Ok(reply["data"].take())
}

fn gh(args: &[&str]) -> Result<Value, String> {
    let mut child = Command::new(find_gh()?)
        .args(args)
        .env("GH_PROMPT_DISABLED", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Couldn't run gh: {e}"))?;

    let stdout = read_in_background(child.stdout.take().unwrap());
    let stderr = read_in_background(child.stderr.take().unwrap());
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() < TIMEOUT => thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("GitHub took too long to respond".into());
            }
        }
    };
    let stdout = stdout.join().unwrap_or_default();
    let stderr = stderr.join().unwrap_or_default();

    let json: Option<Value> = serde_json::from_slice(&stdout).ok();
    match json {
        // GraphQL exits non-zero but still returns the rest of the data when one
        // part fails, for example because a branch has since been deleted.
        Some(json) if status.success() || json["data"].is_object() => Ok(json),
        _ => Err(explain(&String::from_utf8_lossy(&stderr))),
    }
}

fn read_in_background(mut pipe: impl Read + Send + 'static) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut bytes = vec![];
        let _ = pipe.read_to_end(&mut bytes);
        bytes
    })
}

fn explain(stderr: &str) -> String {
    if stderr.contains("gh auth login") || stderr.contains("HTTP 401") {
        return "Not signed in. Run “gh auth login” in Terminal".into();
    }
    if stderr.contains("error connecting") || stderr.contains("dial tcp") {
        return "Can't reach GitHub".into();
    }
    match stderr.lines().find(|l| !l.trim().is_empty()) {
        Some(line) => line.trim_start_matches("gh: ").to_owned(),
        None => "gh failed without an error message".into(),
    }
}

/// Apps opened from Finder don't inherit the shell's PATH, so check the usual places too.
fn find_gh() -> Result<PathBuf, String> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    std::env::split_paths(&path)
        .chain(["/opt/homebrew/bin", "/usr/local/bin", "/opt/local/bin"].map(PathBuf::from))
        .chain([home.join(".local/bin"), home.join(".nix-profile/bin")])
        .map(|dir| dir.join("gh"))
        .find(|gh| gh.is_file())
        .ok_or_else(|| "GitHub CLI not found. Install it with “brew install gh”".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn activity(counts: &[u64]) -> Activity {
        let day = |&count| Day { weekday: 0, count, level: 0 };
        Activity { year_total: 0, weeks: vec![counts.iter().map(day).collect()] }
    }

    #[test]
    fn streak_survives_an_empty_today_but_not_a_gap() {
        assert_eq!(activity(&[5, 0, 1, 2, 3]).streak(), 3);
        assert_eq!(activity(&[5, 0, 1, 2, 0]).streak(), 2);
        assert_eq!(activity(&[5, 1, 0, 0]).streak(), 0);
        assert_eq!(activity(&[]).streak(), 0);
    }

    #[test]
    fn branches_are_deduplicated_and_newest_first() {
        let event = |kind: &str, at: &str, payload: Value| {
            json!({"type": kind, "created_at": at, "repo": {"name": "me/r"}, "payload": payload})
        };
        let events = json!([
            event("PushEvent", "2026-01-01T00:00:00Z", json!({"ref": "refs/heads/main"})),
            event("CreateEvent", "2026-01-03T00:00:00Z", json!({"ref": "a/b", "ref_type": "branch"})),
            event("PushEvent", "2026-01-02T00:00:00Z", json!({"ref": "refs/heads/main"})),
            event("PushEvent", "2026-01-04T00:00:00Z", json!({"ref": "refs/tags/v1"})),
            event("WatchEvent", "2026-01-05T00:00:00Z", json!({})),
        ]);
        let expected = [("me/r", "a/b"), ("me/r", "main")].map(|(r, b)| (r.into(), b.into()));
        assert_eq!(pushed_branches(&events), expected);
    }
}
