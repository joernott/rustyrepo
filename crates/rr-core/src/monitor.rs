//! Release monitors: watch an upstream project (GitHub or GitLab releases
//! and tags, or a web page) for new versions of a package that lives in a
//! local repository, and either report them ("needs attention") or act at
//! once: trigger a GitHub workflow or GitLab pipeline, or download the new
//! packages and publish them in the repository.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::model::{Secret, validate_name};
use crate::secrets::{MasterKey, SecretError};

/// Checked once a day, at 06:00 in the daemon's time zone, unless `schedule`
/// says otherwise.
pub const DEFAULT_SCHEDULE: &str = "0 6 * * *";

/// Tags and releases that look like versions: `1.2.3`, `v1.2`, `release-4.0.1`.
pub const DEFAULT_TAG_PATTERN: &str = r"^(?:v|version-|release-)?(\d+(?:\.\d+)*)$";

fn yes() -> bool {
    true
}
fn is_true(v: &bool) -> bool {
    *v
}
fn is_false(v: &bool) -> bool {
    !*v
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MonitorSpec {
    pub name: String,
    /// The local repository the package is published in.
    pub repository: String,
    /// The package's name in that repository.
    pub package: String,
    pub source: MonitorSource,
    /// Cron expression; default hourly.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule: Option<String>,
    /// true: a new version is reported under "needs attention", where its
    /// action can be started; false: the action runs at once.
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    pub notify: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<MonitorAction>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SourceKind {
    GithubRelease,
    GithubTag,
    GitlabRelease,
    GitlabTag,
    Regex,
}

impl SourceKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::GithubRelease => "github-release",
            Self::GithubTag => "github-tag",
            Self::GitlabRelease => "gitlab-release",
            Self::GitlabTag => "gitlab-tag",
            Self::Regex => "regex",
        }
    }
    pub fn is_release(self) -> bool {
        matches!(self, Self::GithubRelease | Self::GitlabRelease)
    }
    pub fn is_github(self) -> bool {
        matches!(self, Self::GithubRelease | Self::GithubTag)
    }
    pub fn is_gitlab(self) -> bool {
        matches!(self, Self::GitlabRelease | Self::GitlabTag)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MonitorSource {
    #[serde(rename = "type")]
    pub kind: SourceKind,
    /// The project (`https://github.com/owner/name`,
    /// `https://gitlab.example.com/group/name`) or, for `regex`, the page.
    pub url: String,
    /// Releases and tags: which names count, the first group is the
    /// version (default [`DEFAULT_TAG_PATTERN`]). `regex`: searched in the
    /// page, the first group (or the group `version`) is a version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pattern: Option<String>,
    /// API base URL when it can't be derived from `url` (GitHub Enterprise:
    /// `https://host/api/v3`; GitLab: `https://host/api/v4`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_url: Option<String>,
    /// Read access to a private project.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<Secret>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_file: Option<PathBuf>,
    /// Count pre-releases of GitHub and GitLab (default: only releases).
    #[serde(default, skip_serializing_if = "is_false")]
    pub prereleases: bool,
}

/// What happens for a new version. Texts may contain `{version}`, `{tag}`,
/// `{package}` and `{monitor}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case", deny_unknown_fields)]
pub enum MonitorAction {
    /// Downloads the packages and uploads them into the repository.
    Download {
        /// Release assets whose names match (releases only).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        assets: Option<String>,
        /// Files to download.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        urls: Vec<String>,
        /// Replace uploaded files with the same name.
        #[serde(default, skip_serializing_if = "is_false")]
        replace: bool,
    },
    /// `workflow_dispatch` of a GitHub Actions workflow.
    GithubWorkflow {
        /// The project; default: the source's.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        url: Option<String>,
        /// File name (`release.yml`) or id.
        workflow: String,
        #[serde(rename = "ref")]
        git_ref: String,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        inputs: BTreeMap<String, String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        api_url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        token: Option<Secret>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        token_file: Option<PathBuf>,
    },
    /// A GitLab pipeline, started with a pipeline trigger token.
    GitlabPipeline {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        url: Option<String>,
        #[serde(rename = "ref")]
        git_ref: String,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        variables: BTreeMap<String, String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        api_url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        token: Option<Secret>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        token_file: Option<PathBuf>,
    },
}

impl MonitorAction {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Download { .. } => "download",
            Self::GithubWorkflow { .. } => "github-workflow",
            Self::GitlabPipeline { .. } => "gitlab-pipeline",
        }
    }

    fn token_mut(&mut self) -> Option<&mut Secret> {
        match self {
            Self::Download { .. } => None,
            Self::GithubWorkflow { token, .. } | Self::GitlabPipeline { token, .. } => token.as_mut(),
        }
    }

    pub fn token(&self) -> (Option<&Secret>, Option<&PathBuf>) {
        match self {
            Self::Download { .. } => (None, None),
            Self::GithubWorkflow { token, token_file, .. } | Self::GitlabPipeline { token, token_file, .. } => {
                (token.as_ref(), token_file.as_ref())
            }
        }
    }
}

/// Fills `{version}`, `{tag}`, `{package}` and `{monitor}`.
pub fn expand(text: &str, vars: &[(&str, &str)]) -> String {
    let mut out = text.to_string();
    for (k, v) in vars {
        out = out.replace(&format!("{{{k}}}"), v);
    }
    out
}

fn http_url(what: &str, u: &str) -> Result<(), String> {
    if u.starts_with("https://") || u.starts_with("http://") {
        Ok(())
    } else {
        Err(format!("{what}: expected an http(s) URL, got {u:?}"))
    }
}

/// `owner/name` (GitHub) or `group/…/name` (GitLab) of a project URL.
pub fn project_path(url: &str) -> Option<String> {
    let rest = url.split_once("://")?.1;
    let path = rest.split_once('/')?.1.trim_end_matches('/').trim_end_matches(".git");
    (path.split('/').filter(|p| !p.is_empty()).count() >= 2).then(|| path.to_string())
}

impl MonitorSpec {
    pub fn schedule(&self) -> &str {
        self.schedule.as_deref().unwrap_or(DEFAULT_SCHEDULE)
    }

    pub fn validate(&self) -> Result<(), String> {
        validate_name(&self.name)?;
        let me = format!("monitor {}", self.name);
        validate_name(&self.repository).map_err(|e| format!("{me}: repository: {e}"))?;
        if self.package.is_empty() || self.package.contains(char::is_whitespace) || self.package.contains('/') {
            return Err(format!("{me}: invalid package name {:?}", self.package));
        }
        let s = &self.source;
        http_url(&format!("{me}: source url"), &s.url)?;
        if let Some(a) = &s.api_url {
            http_url(&format!("{me}: source api_url"), a)?;
        }
        if s.kind != SourceKind::Regex && project_path(&s.url).is_none() {
            return Err(format!("{me}: source url must name a project, e.g. https://github.com/owner/name"));
        }
        if s.token.is_some() && s.token_file.is_some() {
            return Err(format!("{me}: give token or token_file, not both"));
        }
        match (&s.pattern, s.kind) {
            (None, SourceKind::Regex) => return Err(format!("{me}: a regex source needs a pattern")),
            (Some(p), _) => {
                let re = regex::Regex::new(p).map_err(|e| format!("{me}: pattern: {e}"))?;
                if re.captures_len() < 2 {
                    return Err(format!("{me}: pattern needs a group that captures the version"));
                }
            }
            (None, _) => {}
        }
        if let Some(a) = &self.action {
            if let (Some(_), Some(_)) = a.token() {
                return Err(format!("{me}: action: give token or token_file, not both"));
            }
            match a {
                MonitorAction::Download { assets, urls, .. } => {
                    if let Some(p) = assets {
                        if !s.kind.is_release() {
                            return Err(format!("{me}: action assets need a release source; give urls"));
                        }
                        regex::Regex::new(p).map_err(|e| format!("{me}: action assets: {e}"))?;
                    }
                    if assets.is_none() && urls.is_empty() {
                        return Err(format!("{me}: the download action needs assets or urls"));
                    }
                    for u in urls {
                        http_url(&format!("{me}: action url"), u)?;
                    }
                }
                MonitorAction::GithubWorkflow { url, workflow, git_ref, api_url, .. } => {
                    let project = url.as_deref().unwrap_or(&s.url);
                    if project_path(project).is_none() || (url.is_none() && !s.kind.is_github()) {
                        return Err(format!("{me}: the workflow action needs the project url"));
                    }
                    if workflow.is_empty() || git_ref.is_empty() {
                        return Err(format!("{me}: the workflow action needs workflow and ref"));
                    }
                    if let Some(a) = api_url {
                        http_url(&format!("{me}: action api_url"), a)?;
                    }
                }
                MonitorAction::GitlabPipeline { url, git_ref, api_url, .. } => {
                    let project = url.as_deref().unwrap_or(&s.url);
                    if project_path(project).is_none() || (url.is_none() && !s.kind.is_gitlab()) {
                        return Err(format!("{me}: the pipeline action needs the project url"));
                    }
                    if git_ref.is_empty() {
                        return Err(format!("{me}: the pipeline action needs ref"));
                    }
                    if let Some(a) = api_url {
                        http_url(&format!("{me}: action api_url"), a)?;
                    }
                }
            }
            if matches!(a, MonitorAction::GithubWorkflow { .. } | MonitorAction::GitlabPipeline { .. })
                && a.token() == (None, None)
            {
                return Err(format!("{me}: the {} action needs a token or token_file", a.kind()));
            }
        }
        Ok(())
    }

    fn secrets_mut(&mut self) -> Vec<&mut Secret> {
        let mut v = Vec::new();
        if let Some(t) = self.source.token.as_mut() {
            v.push(t);
        }
        if let Some(t) = self.action.as_mut().and_then(MonitorAction::token_mut) {
            v.push(t);
        }
        v
    }

    /// Seals inline secrets with the master key.
    pub fn seal_secrets(&mut self, key: &MasterKey) -> Result<(), SecretError> {
        for s in self.secrets_mut() {
            *s = s.seal(key)?;
        }
        Ok(())
    }

    pub fn has_inline_secrets(&self) -> bool {
        self.source.token.is_some() || self.action.as_ref().is_some_and(|a| a.token().0.is_some())
    }

    /// Copy without secret values (for display and export).
    pub fn redacted(&self) -> Self {
        let mut c = self.clone();
        for s in c.secrets_mut() {
            *s = Secret::redacted();
        }
        c
    }

    /// Takes stored secrets for values sent back as `<redacted>`, and keeps
    /// stored (sealed) values whose plaintext did not change.
    pub fn keep_secrets(&mut self, old: Option<&Self>, key: Option<&MasterKey>) -> Result<(), String> {
        let marker = Secret::redacted();
        let mut old = old.cloned();
        let olds: Vec<Option<Secret>> = match old.as_mut() {
            Some(o) => {
                let src = o.source.token.clone();
                let act = o.action.as_mut().and_then(MonitorAction::token_mut).cloned();
                vec![src, act]
            }
            None => vec![None, None],
        };
        let name = self.name.clone();
        let slots = [self.source.token.as_mut(), self.action.as_mut().and_then(MonitorAction::token_mut)];
        for (slot, old) in slots.into_iter().zip(olds) {
            let Some(slot) = slot else { continue };
            if *slot == marker {
                *slot = old.ok_or_else(|| {
                    format!("monitor {name}: the token is redacted and no stored value exists; give it")
                })?;
            } else if let Some(o) = old
                && let (Ok(a), Ok(b)) = (slot.reveal(key), o.reveal(key))
                && a == b
            {
                *slot = o;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(yaml: &str) -> Result<MonitorSpec, String> {
        let m: MonitorSpec = serde_saphyr::from_str(yaml).map_err(|e| e.to_string())?;
        m.validate()?;
        Ok(m)
    }

    #[test]
    fn specs() {
        let m = parse(
            "name: rr\nrepository: tools\npackage: rustyrepo\nsource:\n  type: github-release\n  url: https://github.com/o/rustyrepo\n\
             action:\n  type: download\n  assets: '\\.x86_64\\.rpm$'\n",
        )
        .unwrap();
        assert!(m.notify);
        assert_eq!(m.schedule(), DEFAULT_SCHEDULE);
        assert_eq!(project_path(&m.source.url).as_deref(), Some("o/rustyrepo"));
        let m = parse(
            "name: rr\nrepository: tools\npackage: rr\nnotify: false\nsource:\n  type: gitlab-tag\n  url: https://gl.example/g/sub/p.git\n\
             action:\n  type: gitlab-pipeline\n  ref: main\n  token: secret\n  variables:\n    VERSION: '{version}'\n",
        )
        .unwrap();
        assert_eq!(project_path(&m.source.url).as_deref(), Some("g/sub/p"));
        assert_eq!(expand("v={version} t={tag}", &[("version", "1.2"), ("tag", "v1.2")]), "v=1.2 t=v1.2");

        for (bad, why) in [
            ("source:\n  type: regex\n  url: https://x.example/dl/\n", "needs a pattern"),
            ("source:\n  type: regex\n  url: https://x.example/\n  pattern: 'x-[0-9.]+'\n", "captures the version"),
            ("source:\n  type: github-tag\n  url: https://github.com/\n", "name a project"),
            (
                "source:\n  type: github-tag\n  url: https://github.com/o/p\naction:\n  type: download\n  assets: rpm\n",
                "release source",
            ),
            (
                "source:\n  type: github-tag\n  url: https://github.com/o/p\naction:\n  type: github-workflow\n  workflow: r.yml\n  ref: main\n",
                "token",
            ),
            (
                "source:\n  type: regex\n  url: https://x/\n  pattern: 'a-(.*)'\naction:\n  type: github-workflow\n  workflow: r.yml\n  ref: main\n  token: t\n",
                "project url",
            ),
            ("source:\n  type: github-tag\n  url: ftp://github.com/o/p\n", "http(s)"),
        ] {
            let e = parse(&format!("name: m\nrepository: r\npackage: p\n{bad}")).unwrap_err();
            assert!(e.contains(why), "{bad}: {e}");
        }
        assert!(parse("name: m\nrepository: r\npackage: p\nsource:\n  type: github-tag\n  url: https://github.com/o/p\n  extra: 1\n").is_err());
    }

    #[test]
    fn secrets() {
        let key = MasterKey::generate().unwrap();
        let mut m = parse(
            "name: m\nrepository: r\npackage: p\nsource:\n  type: github-release\n  url: https://github.com/o/p\n  token: read\n\
             action:\n  type: github-workflow\n  workflow: build.yml\n  ref: main\n  token: write\n",
        )
        .unwrap();
        m.seal_secrets(&key).unwrap();
        assert!(!serde_json::to_string(&m).unwrap().contains("read"));
        let shown = m.redacted();
        assert!(serde_json::to_string(&shown).unwrap().contains("<redacted>"));
        // Sent back redacted: the stored values stay.
        let mut back = shown.clone();
        back.keep_secrets(Some(&m), Some(&key)).unwrap();
        assert_eq!(back, m);
        // Same plaintext again: the sealed value is kept (no change).
        let mut again = parse(
            "name: m\nrepository: r\npackage: p\nsource:\n  type: github-release\n  url: https://github.com/o/p\n  token: read\n\
             action:\n  type: github-workflow\n  workflow: build.yml\n  ref: main\n  token: write\n",
        )
        .unwrap();
        again.keep_secrets(Some(&m), Some(&key)).unwrap();
        assert_eq!(again, m);
        assert!(shown.clone().keep_secrets(None, Some(&key)).is_err());
    }
}
