// SPDX-License-Identifier: AGPL-3.0-or-later

//! A git dependency pinned by commit in a Cargo.toml: reading the pin,
//! moving it, and the pull request that moves it.

use crate::github::{Compare, LISTED_COMMITS, short};

/// The manifest that pins the source, and the lock file `cargo update` rewrites.
pub const MANIFEST: &str = "Cargo.toml";
pub const LOCK: &str = "Cargo.lock";

/// The lines of `text` that describe the dependency on `source`: the
/// inline table on the line naming its git URL, or the whole `[...]` table
/// that line is in.
fn table(lines: &[&str], source: &str) -> Option<(usize, usize)> {
    let at = lines.iter().position(|line| names(line, source))?;
    // An inline dependency owns only its own revision, including when it has none.
    if lines[at]
        .split_once('=')
        .is_some_and(|(_, value)| value.trim_start().starts_with('{'))
    {
        return Some((at, at + 1));
    }
    let header = |line: &&str| line.trim_start().starts_with('[');
    let start = lines[..at].iter().rposition(header).map_or(0, |i| i + 1);
    let end = lines[at + 1..]
        .iter()
        .position(header)
        .map_or(lines.len(), |i| at + 1 + i);
    Some((start, end))
}

/// Whether `line` has the git URL of `source`: the whole repository name,
/// with or without `.git`, not a longer name starting with it.
fn names(line: &str, source: &str) -> bool {
    let Some((start, end)) = field(line, "git") else {
        return false;
    };
    let url = line[start..end].trim_end_matches('/');
    let url = url.strip_suffix(".git").unwrap_or(url);
    url.strip_prefix("https://github.com/") == Some(source)
}

/// The quoted value assigned to a bare key, excluding comments and text inside other strings.
fn field(line: &str, key: &str) -> Option<(usize, usize)> {
    let mut chars = line.char_indices();
    let mut after = 0;
    while let Some((open, quote)) = chars.find(|(_, c)| matches!(c, '"' | '\'' | '#')) {
        if quote == '#' {
            return None;
        }

        // A backslash escapes the next character only in a double-quoted TOML string.
        let mut escaped = false;
        let (end, _) = chars.find(|(_, c)| {
            let closes = *c == quote && !escaped;
            escaped = quote == '"' && *c == '\\' && !escaped;
            closes
        })?;
        let prefix = line[after..open]
            .trim_end()
            .strip_suffix('=')
            .and_then(|lhs| lhs.trim_end().strip_suffix(key))
            .map(str::trim_end);
        if prefix.is_some_and(|p| p.is_empty() || p.ends_with(['{', ','])) {
            return Some((open + 1, end));
        }
        after = end + 1;
    }
    None
}

/// The commit `manifest` pins `source` at.
pub fn pinned(manifest: &str, source: &str) -> Option<String> {
    let lines: Vec<&str> = manifest.lines().collect();
    let (start, end) = table(&lines, source)?;
    lines[start..end].iter().find_map(|line| {
        let (from, to) = field(line, "rev")?;
        Some(line[from..to].to_owned())
    })
}

/// `manifest` with `source` pinned at `commit` instead.
pub fn set(manifest: &str, source: &str, commit: &str) -> Result<String, String> {
    let mut lines: Vec<String> = manifest.lines().map(str::to_owned).collect();
    let borrowed: Vec<&str> = lines.iter().map(String::as_str).collect();
    let (start, end) = table(&borrowed, source)
        .ok_or_else(|| format!("{MANIFEST} has no git dependency on {source}"))?;
    let found = (start..end).find_map(|i| field(&lines[i], "rev").map(|range| (i, range)));
    let Some((i, (from, to))) = found else {
        return Err(format!("{MANIFEST} pins no commit of {source}"));
    };
    lines[i].replace_range(from..to, commit);

    let mut out = lines.join("\n");
    if manifest.ends_with('\n') {
        out.push('\n');
    }
    Ok(out)
}

/// The pull request title, also its commit's subject.
pub fn title(package: &str, source: &str, commit: &str) -> String {
    format!("chore(deps): bump {package} to {source} {}", short(commit))
}

/// What the pull request body needs.
pub struct Bump<'a> {
    pub package: &'a str,
    pub source: &'a str,
    pub rev: &'a str,
    pub from: &'a str,
    pub to: &'a str,
    pub branch: &'a str,
    /// The commits between the two pins.
    pub compare: &'a Compare,
}

pub fn body(bump: &Bump) -> String {
    let Bump {
        package,
        source,
        rev,
        from,
        to,
        branch,
        compare,
    } = bump;
    format!(
        "Moves `{package}` in `{MANIFEST}` and `{LOCK}` from `{}` to `{}`, the head of \
         [{source}](https://github.com/{source}) `{rev}`: {} new commits \
         (latest {LISTED_COMMITS} below), https://github.com/{source}/compare/{from}...{to}\n\n\
         {}\n\n\
         CI here builds against the new commit. Fix what it breaks on `{branch}`; \
         the next run moves the pin on top of the fixes.\n\n\
         Opened by AnkiQuest/AnkiQuest-Sync.",
        short(from),
        short(to),
        compare.total,
        compare.listing()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::github::Commit;

    const OLD: &str = "bd8932bb33d68bf0ac0e4367b154eec837f7fad2";
    const NEW: &str = "0123456789abcdef0123456789abcdef01234567";

    /// AnkiQuest-Anki's Cargo.toml has the pin in a table of its own.
    const TABLE: &str = "[workspace.dependencies.linkcheck]\n\
        git = \"https://github.com/ankitects/linkcheck.git\"\n\
        rev = \"2c7c081b148f8c1053df33768bc99f05311cb9a0\"\n\
        \n\
        [workspace.dependencies.fsrs]\n\
        git = \"https://github.com/open-spaced-repetition/fsrs-rs.git\"\n\
        rev = \"bd8932bb33d68bf0ac0e4367b154eec837f7fad2\"\n\
        \n\
        [workspace.dependencies]\n\
        anki = { path = \"rslib\" }\n";

    #[test]
    fn reads_the_pin_in_its_table() {
        assert_eq!(
            pinned(TABLE, "open-spaced-repetition/fsrs-rs").as_deref(),
            Some(OLD)
        );
        assert_eq!(
            pinned(TABLE, "ankitects/linkcheck").as_deref(),
            Some("2c7c081b148f8c1053df33768bc99f05311cb9a0")
        );
        // The fork it replaced is another source
        assert_eq!(pinned(TABLE, "JSchoreels/fsrs-rs"), None);
    }

    #[test]
    fn moves_only_that_pin() {
        let moved = set(TABLE, "open-spaced-repetition/fsrs-rs", NEW).unwrap();
        assert_eq!(moved, TABLE.replace(OLD, NEW));
        assert_eq!(
            pinned(&moved, "ankitects/linkcheck").as_deref(),
            Some("2c7c081b148f8c1053df33768bc99f05311cb9a0")
        );
    }

    /// A source is matched by its whole name, not a longer one starting with it.
    #[test]
    fn longer_name_is_another_source() {
        let text = format!(
            "[dependencies]
fsrs = {{ git = \"https://github.com/open-spaced-repetition/fsrs-rs-extra.git\", rev = \"{OLD}\" }}
"
        );
        assert_eq!(pinned(&text, "open-spaced-repetition/fsrs-rs"), None);
    }

    #[test]
    fn only_the_git_value_owns_a_pin() {
        let source = "open-spaced-repetition/fsrs-rs";
        let url = format!("https://github.com/{source}");
        let text = format!(
            "[dependencies]\n\
             # old = {{ git = \"{url}\", rev = \"retired\" }}\n\
             other = {{ git = \"https://github.com/example/other\", rev = \"another\" }} # \"{url}\"\n\
             fsrs = {{ git = \"{url}.git/\", rev = \"{OLD}\" }}\n"
        );
        assert_eq!(pinned(&text, source).as_deref(), Some(OLD));
        assert_eq!(set(&text, source, NEW).unwrap(), text.replace(OLD, NEW));
    }

    #[test]
    fn a_subpath_is_not_the_repo() {
        let source = "open-spaced-repetition/fsrs-rs";
        let text = format!(
            "[dependencies]\nfsrs = {{ git = \"https://github.com/{source}/other\", rev = \"{OLD}\" }}\n"
        );
        assert_eq!(pinned(&text, source), None);
    }

    #[test]
    fn a_branch_does_not_take_a_rev() {
        let source = "open-spaced-repetition/fsrs-rs";
        let text = format!(
            "[dependencies]\n\
             fsrs = {{ git = 'https://github.com/{source}', branch = 'main' }}\n\
             other = {{ git = 'https://github.com/example/other', rev = '{OLD}' }}\n"
        );
        assert_eq!(pinned(&text, source), None);
        assert_eq!(
            set(&text, source, NEW).unwrap_err(),
            format!("{MANIFEST} pins no commit of {source}")
        );
    }

    #[test]
    fn inline_table() {
        let text = format!(
            "[dependencies]\nfsrs = {{ git = \"https://github.com/open-spaced-repetition/fsrs-rs.git\", rev = \"{OLD}\" }}\nprevious = {{ git = \"https://github.com/a/prev.git\", rev = \"x\" }}\n"
        );
        assert_eq!(
            pinned(&text, "open-spaced-repetition/fsrs-rs").as_deref(),
            Some(OLD)
        );
        assert_eq!(pinned(&text, "a/prev").as_deref(), Some("x"));
        assert_eq!(
            set(&text, "open-spaced-repetition/fsrs-rs", NEW).unwrap(),
            text.replace(OLD, NEW)
        );
    }

    #[test]
    fn missing_pin_is_an_error() {
        let branch = "[dependencies.fsrs]\ngit = \"https://github.com/open-spaced-repetition/fsrs-rs.git\"\nbranch = \"main\"\n";
        assert_eq!(pinned(branch, "open-spaced-repetition/fsrs-rs"), None);
        assert_eq!(
            set(branch, "open-spaced-repetition/fsrs-rs", NEW).unwrap_err(),
            "Cargo.toml pins no commit of open-spaced-repetition/fsrs-rs"
        );
        assert_eq!(
            set("", "open-spaced-repetition/fsrs-rs", NEW).unwrap_err(),
            "Cargo.toml has no git dependency on open-spaced-repetition/fsrs-rs"
        );
    }

    #[test]
    fn title_and_body() {
        assert_eq!(
            title("fsrs", "open-spaced-repetition/fsrs-rs", NEW),
            "chore(deps): bump fsrs to open-spaced-repetition/fsrs-rs 0123456789"
        );
        let commits: Vec<Commit> = (0..60)
            .map(|n| Commit {
                sha: format!("{n:02}{NEW}"),
                subject: format!("commit {n}"),
            })
            .collect();
        let b = body(&Bump {
            package: "fsrs",
            source: "open-spaced-repetition/fsrs-rs",
            rev: "main",
            from: OLD,
            to: NEW,
            branch: "sync/open-spaced-repetition/fsrs-rs-main",
            compare: &Compare { total: 60, commits },
        });
        assert!(b.starts_with(
            "Moves `fsrs` in `Cargo.toml` and `Cargo.lock` from `bd8932bb33` to `0123456789`"
        ));
        assert!(b.contains("60 new commits (latest 50 below)"));
        assert!(b.contains("- 1001234567 commit 10\n"));
        assert!(!b.contains("commit 9\n"));
        assert!(b.contains("Fix what it breaks on `sync/open-spaced-repetition/fsrs-rs-main`"));
        assert!(b.ends_with("Opened by AnkiQuest/AnkiQuest-Sync."));
    }
}
