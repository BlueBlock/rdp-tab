//! Pure-Rust fuzzy matching and candidate ranking for the `Ctrl+K` Quick Switcher.
//!
//! Searches uniformly across open tabs, saved `hosts.toml` entries, discovered
//! read-only `.rdp` files, and an optional Quick Connect fallback.

use std::path::PathBuf;

use crate::hosts::HostEntry;
use crate::tabs::TabId;

/// Category of an item surfaced in the `Ctrl+K` Quick Switcher.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SwitcherItemKind {
    /// Currently open tab in the workspace.
    OpenTab {
        /// Open tab identifier.
        tab_id: TabId,
        /// Short status badge text (e.g. `"Live"`, `"Connecting"`, `"Disconnected"`).
        status_label: String,
        /// Whether the session is currently live.
        is_live: bool,
        /// Whether this tab is currently focused.
        is_active: bool,
    },
    /// Saved host entry from `hosts.toml`.
    SavedHost {
        /// Stable host ID in `hosts.toml`.
        host_id: String,
    },
    /// Read-only `.rdp` file discovered in a watched folder.
    ImportedRdp {
        /// Source `.rdp` file path on disk.
        source_path: PathBuf,
        /// Whether the `.rdp` file carries an `rdpsign.exe` signature block.
        is_signed: bool,
    },
    /// Direct Quick Connect fallback parsed from the raw query string.
    QuickConnect,
}

impl SwitcherItemKind {
    const fn base_priority(&self) -> u8 {
        match self {
            Self::OpenTab { .. } => 0,
            Self::SavedHost { .. } => 1,
            Self::ImportedRdp { .. } => 2,
            Self::QuickConnect => 3,
        }
    }
}

/// Single searchable candidate fed into [`rank_switcher_candidates`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwitcherCandidate {
    /// Candidate kind and metadata.
    pub kind: SwitcherItemKind,
    /// Primary display title (typically host name).
    pub title: String,
    /// Secondary display line (endpoint, folder, tags, or source file).
    pub subtitle: String,
    /// Additional searchable strings (folder, tags, address, username, gateway).
    pub search_fields: Vec<String>,
    /// Launchable [`HostEntry`] for saved hosts, `.rdp` imports, or quick connect.
    pub host: Option<HostEntry>,
}

/// Ranked result emitted by [`rank_switcher_candidates`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwitcherMatch {
    /// Matched candidate.
    pub candidate: SwitcherCandidate,
    /// Composite relevance score (higher is better).
    pub score: i32,
    /// Character indices inside `candidate.title` matched by the query (sorted, deduplicated).
    pub title_match_indices: Vec<usize>,
}

/// Computes a case-insensitive fuzzy subsequence score for `needle` inside `haystack`.
///
/// Returns `Some((score, matched_char_indices))` when every character in `needle` appears
/// in order inside `haystack`, or `None` if it does not match.
pub fn fuzzy_match_score(needle: &str, haystack: &str) -> Option<(i32, Vec<usize>)> {
    let q: Vec<char> = needle.chars().flat_map(char::to_lowercase).collect();
    if q.is_empty() {
        return Some((0, Vec::new()));
    }
    let h_orig: Vec<char> = haystack.chars().collect();
    let h_lower: Vec<char> = h_orig
        .iter()
        .map(|c| c.to_lowercase().next().unwrap_or(*c))
        .collect();

    if q.len() > h_lower.len() {
        return None;
    }

    // Fast exact / substring bonuses check after finding the best boundary-aware alignment.
    let mut indices = Vec::with_capacity(q.len());
    let mut h_idx = 0usize;
    let mut score: i32 = 0;
    let mut prev_match: Option<usize> = None;

    for &qc in &q {
        let mut found = None;
        let mut fallback = None;

        for (i, &hc) in h_lower.iter().enumerate().skip(h_idx) {
            if hc == qc {
                if fallback.is_none() {
                    fallback = Some(i);
                }
                let is_consecutive = prev_match.is_some_and(|p| p + 1 == i);
                let is_boundary = is_word_boundary(&h_orig, i);
                if is_consecutive || is_boundary {
                    found = Some(i);
                    break;
                }
            }
        }

        let pos = found.or(fallback)?;
        indices.push(pos);

        // Base match score + bonuses for consecutive runs and word boundaries.
        score += 10;
        if pos == 0 {
            score += 20;
        } else if is_word_boundary(&h_orig, pos) {
            score += 15;
        }
        if let Some(prev) = prev_match {
            if pos == prev + 1 {
                score += 14;
            } else {
                let gap = i32::try_from(pos - prev - 1).unwrap_or(16).min(16);
                score -= gap;
            }
        }
        prev_match = Some(pos);
        h_idx = pos + 1;
    }

    let q_str: String = q.iter().collect();
    let h_str: String = h_lower.iter().collect();
    if h_str == q_str {
        score += 80;
    } else if h_str.starts_with(&q_str) {
        score += 40;
    } else if h_str.contains(&q_str) {
        score += 22;
    }

    // Slight preference for tighter matches (shorter targets when equal).
    let extra_len = i32::try_from(h_orig.len().saturating_sub(q.len()))
        .unwrap_or(40)
        .min(40);
    score -= extra_len / 4;

    Some((score, indices))
}

fn is_word_boundary(chars: &[char], idx: usize) -> bool {
    if idx == 0 {
        return true;
    }
    let prev = chars[idx - 1];
    let curr = chars[idx];
    matches!(prev, ' ' | '/' | '\\' | '-' | '_' | '.' | ':' | '@' | '#')
        || (prev.is_lowercase() && curr.is_uppercase())
}

/// Filters and ranks `candidates` against `query`, appending a [`SwitcherItemKind::QuickConnect`]
/// fallback whenever `query` parses as a valid direct RDP target.
pub fn rank_switcher_candidates(
    query: &str,
    candidates: Vec<SwitcherCandidate>,
) -> Vec<SwitcherMatch> {
    let trimmed = query.trim();
    let tokens: Vec<&str> = trimmed.split_whitespace().collect();

    let mut ranked: Vec<SwitcherMatch> = if tokens.is_empty() {
        let mut all: Vec<SwitcherMatch> = candidates
            .into_iter()
            .map(|candidate| {
                let bonus = match &candidate.kind {
                    SwitcherItemKind::OpenTab {
                        is_active: true, ..
                    } => 300,
                    SwitcherItemKind::OpenTab { .. } => 200,
                    SwitcherItemKind::SavedHost { .. } => 100,
                    SwitcherItemKind::ImportedRdp { .. } => 50,
                    SwitcherItemKind::QuickConnect => 0,
                };
                SwitcherMatch {
                    candidate,
                    score: bonus,
                    title_match_indices: Vec::new(),
                }
            })
            .collect();
        all.sort_by(|a, b| {
            a.candidate
                .kind
                .base_priority()
                .cmp(&b.candidate.kind.base_priority())
                .then_with(|| b.score.cmp(&a.score))
                .then_with(|| {
                    a.candidate
                        .title
                        .to_ascii_lowercase()
                        .cmp(&b.candidate.title.to_ascii_lowercase())
                })
        });
        all
    } else {
        let mut matched = Vec::new();
        for candidate in candidates {
            if let Some((mut score, title_indices)) = score_candidate(&candidate, &tokens) {
                // Mild tie-breaker favoring open tabs over saved hosts over .rdp files.
                score += match candidate.kind {
                    SwitcherItemKind::OpenTab { .. } => 18,
                    SwitcherItemKind::SavedHost { .. } => 8,
                    SwitcherItemKind::ImportedRdp { .. } => 4,
                    SwitcherItemKind::QuickConnect => 0,
                };
                matched.push(SwitcherMatch {
                    candidate,
                    score,
                    title_match_indices: title_indices,
                });
            }
        }
        matched.sort_by(|a, b| {
            b.score
                .cmp(&a.score)
                .then_with(|| {
                    a.candidate
                        .kind
                        .base_priority()
                        .cmp(&b.candidate.kind.base_priority())
                })
                .then_with(|| {
                    a.candidate
                        .title
                        .to_ascii_lowercase()
                        .cmp(&b.candidate.title.to_ascii_lowercase())
                })
        });
        matched
    };

    maybe_append_quick_connect(trimmed, &mut ranked);
    ranked
}

fn maybe_append_quick_connect(trimmed: &str, ranked: &mut Vec<SwitcherMatch>) {
    // Offer direct Quick Connect when the user typed a valid host[:port] or user@host[:port].
    if trimmed.is_empty() || trimmed.chars().any(char::is_whitespace) {
        return;
    }
    let Some(entry) = HostEntry::from_quick_connect(trimmed) else {
        return;
    };
    let already_exact = ranked.iter().any(|m| {
        m.candidate.host.as_ref().is_some_and(|h| {
            h.endpoint().eq_ignore_ascii_case(&entry.endpoint())
                && h.username.as_deref().map(str::to_ascii_lowercase)
                    == entry.username.as_deref().map(str::to_ascii_lowercase)
        })
    });
    if already_exact {
        return;
    }
    let subtitle = match &entry.username {
        Some(user) => format!("Quick Connect as {user} -> {}", entry.endpoint()),
        None => format!("Quick Connect -> {}", entry.endpoint()),
    };
    ranked.push(SwitcherMatch {
        candidate: SwitcherCandidate {
            kind: SwitcherItemKind::QuickConnect,
            title: format!("Connect to {trimmed}"),
            subtitle,
            search_fields: Vec::new(),
            host: Some(entry),
        },
        score: i32::MIN + 1,
        title_match_indices: Vec::new(),
    });
}

fn score_candidate(candidate: &SwitcherCandidate, tokens: &[&str]) -> Option<(i32, Vec<usize>)> {
    let mut total_score = 0i32;
    let mut all_title_indices = Vec::new();

    for &tok in tokens {
        let mut best_token_score: Option<i32> = None;

        if let Some((s, indices)) = fuzzy_match_score(tok, &candidate.title) {
            best_token_score = Some(s.saturating_mul(2) + 20);
            all_title_indices.extend(indices);
        }

        if let Some((s, _)) = fuzzy_match_score(tok, &candidate.subtitle) {
            best_token_score = Some(best_token_score.map_or(s, |cur| cur.max(s)));
        }

        for field in &candidate.search_fields {
            let effective_tok = tok.strip_prefix('#').unwrap_or(tok);
            if !effective_tok.is_empty()
                && let Some((s, _)) = fuzzy_match_score(effective_tok, field)
            {
                let boosted = s + 6;
                best_token_score = Some(best_token_score.map_or(boosted, |cur| cur.max(boosted)));
            }
        }

        total_score += best_token_score?;
    }

    all_title_indices.sort_unstable();
    all_title_indices.dedup();
    Some((total_score, all_title_indices))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host_candidate(
        id: &str,
        name: &str,
        folder: &str,
        addr: &str,
        tags: &[&str],
    ) -> SwitcherCandidate {
        let mut entry = HostEntry::from_quick_connect(addr).unwrap();
        entry.id = id.to_owned();
        entry.name = name.to_owned();
        entry.folder = folder.to_owned();
        entry.tags = tags.iter().map(|t| (*t).to_owned()).collect();
        SwitcherCandidate {
            kind: SwitcherItemKind::SavedHost {
                host_id: id.to_owned(),
            },
            title: name.to_owned(),
            subtitle: format!("{addr} · {folder}"),
            search_fields: [vec![folder.to_owned(), addr.to_owned()], entry.tags.clone()].concat(),
            host: Some(entry),
        }
    }

    #[test]
    fn fuzzy_matches_subsequences_and_prefers_boundaries() {
        let (s_exact, idx_exact) = fuzzy_match_score("dc01", "DC01-Prod").unwrap();
        let (s_sub, _) = fuzzy_match_score("dc01", "dev-cluster-01").unwrap();
        assert!(s_exact > s_sub);
        assert_eq!(idx_exact, vec![0, 1, 2, 3]);
        assert!(fuzzy_match_score("xyz", "win-box-01").is_none());
    }

    #[test]
    fn ranks_open_tabs_saved_hosts_rdp_files_and_quick_connect() {
        let candidates = vec![
            SwitcherCandidate {
                kind: SwitcherItemKind::OpenTab {
                    tab_id: TabId(1),
                    status_label: "Live".to_owned(),
                    is_live: true,
                    is_active: true,
                },
                title: "Win11 Build".to_owned(),
                subtitle: "192.0.2.10:3389".to_owned(),
                search_fields: vec!["rust".to_owned()],
                host: None,
            },
            host_candidate(
                "sql-01",
                "SQL Primary",
                "Prod/DB",
                "192.0.2.40:3389",
                &["sql", "prod"],
            ),
            SwitcherCandidate {
                kind: SwitcherItemKind::ImportedRdp {
                    source_path: PathBuf::from("C:\\rdp\\EdgeGW.rdp"),
                    is_signed: true,
                },
                title: "EdgeGW".to_owned(),
                subtitle: "gw.example.invalid:3389 · Signed .rdp".to_owned(),
                search_fields: vec!["rdp".to_owned(), "edge".to_owned()],
                host: HostEntry::from_quick_connect("gw.example.invalid:3389"),
            },
        ];

        // Empty query puts open tabs first, then saved hosts, then imported .rdp files.
        let empty = rank_switcher_candidates("", candidates.clone());
        assert_eq!(empty.len(), 3);
        assert!(matches!(
            empty[0].candidate.kind,
            SwitcherItemKind::OpenTab { .. }
        ));
        assert!(matches!(
            empty[1].candidate.kind,
            SwitcherItemKind::SavedHost { .. }
        ));
        assert!(matches!(
            empty[2].candidate.kind,
            SwitcherItemKind::ImportedRdp { .. }
        ));

        // Multi-token query matches folder + tag cleanly.
        let sql = rank_switcher_candidates("prod sql", candidates.clone());
        assert_eq!(sql.len(), 1);
        assert_eq!(sql[0].candidate.title, "SQL Primary");

        // Direct host query appends Quick Connect fallback.
        let direct = rank_switcher_candidates("ops@198.51.100.7:3391", candidates);
        assert_eq!(direct.len(), 1);
        assert!(matches!(
            direct[0].candidate.kind,
            SwitcherItemKind::QuickConnect
        ));
        assert_eq!(direct[0].candidate.host.as_ref().unwrap().port, 3391);
    }
}
