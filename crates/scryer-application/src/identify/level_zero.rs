use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

use super::{
    BatchFile, Candidate, DeterministicAttempt, Dossier, DossierDraft, DossierError, FolderContext,
    KnownNeighbor, ParsedName, Redactor, Release, ServerEnvelope, Subject,
};
use crate::LibraryFile;
use scryer_domain::ExternalId;
use scryer_release_parser::ParsedReleaseMetadata;

/// A projection of a scan result and its existing filename parse. All paths
/// are library-relative, with '/' separators, and sizes come from the scan.
pub struct ScanVideo<'a> {
    pub relative_path: &'a str,
    pub size_bytes: u64,
    pub parsed: &'a ParsedName,
    pub release_key: &'a str,
    pub release_label: &'a str,
}

impl<'a> ScanVideo<'a> {
    /// Construct from scan metadata. If size is unavailable, the caller can
    /// defer the dossier rather than stat the file during identification.
    pub fn from_scan(
        file: &LibraryFile,
        relative_path: &'a str,
        parsed: &'a ParsedName,
        release_key: &'a str,
        release_label: &'a str,
    ) -> Option<Self> {
        Some(Self {
            relative_path,
            size_bytes: file.size_bytes?.try_into().ok()?,
            parsed,
            release_key,
            release_label,
        })
    }

    fn name(&self) -> &str {
        self.relative_path.rsplit('/').next().unwrap_or_default()
    }

    fn directory(&self) -> &str {
        self.relative_path
            .rsplit_once('/')
            .map_or("", |(dir, _)| dir)
    }
}

impl From<&ParsedReleaseMetadata> for ParsedName {
    fn from(parsed: &ParsedReleaseMetadata) -> Self {
        // The parser already owns the wire spelling of its family and markers.
        fn label(value: impl serde::Serialize) -> String {
            match serde_json::to_value(value) {
                Ok(serde_json::Value::String(label)) => label,
                _ => unreachable!("release parser emits these categories as strings"),
            }
        }
        let episode = parsed.episode.as_ref();
        Self {
            title_clean: parsed.normalized_title.clone(),
            year: parsed.year.and_then(|year| u64::try_from(year).ok()),
            parse_family: label(parsed.parse_family),
            season: episode.and_then(|item| item.season).map(u64::from),
            episode_numbers: episode
                .into_iter()
                .flat_map(|item| item.episode_numbers.iter().copied())
                .map(u64::from)
                .collect(),
            absolute_episode: episode
                .and_then(|item| item.absolute_episode)
                .map(u64::from),
            special_kind: episode.and_then(|item| item.special_kind).map(label),
            source: parsed
                .source
                .as_ref()
                .map(|source| source.as_str().to_owned()),
            resolution: parsed.quality.clone(),
            video_codec: parsed
                .video_codec
                .as_ref()
                .map(|codec| codec.as_str().to_owned()),
            release_group: parsed.release_group.clone(),
        }
    }
}

/// Bounded metadata from the caller's scan and catalog page. PMD order is
/// preserved. Neighbor references and the heuristic leader use c1-based keys.
pub struct LevelZero<'a> {
    pub target_path: &'a str,
    pub folder_videos: &'a [ScanVideo<'a>],
    pub folder_scope: bool,
    pub facet_hint: String,
    pub sidecar_subtitles: Vec<String>,
    pub sibling_folders: Vec<String>,
    pub known_neighbors: Vec<KnownNeighbor>,
    pub deterministic_attempt: DeterministicAttempt,
    pub candidates: Vec<(Candidate, Vec<ExternalId>)>,
    pub server_envelope: ServerEnvelope,
}

#[derive(Default)]
struct ReleaseFacts {
    sizes: Vec<u64>,
    episodes: BTreeSet<u64>,
    special_count: u64,
}

impl LevelZero<'_> {
    pub fn generate(self, redactor: &Redactor) -> Result<Dossier, DossierError> {
        let videos = sorted_videos(self.folder_videos);
        let target = videos
            .iter()
            .copied()
            .find(|file| file.relative_path == self.target_path)
            .ok_or(DossierError::Reference)?;
        let directory = target.directory();
        if videos.len() != self.folder_videos.len()
            || videos
                .iter()
                .any(|file| file.directory() != directory || !relative_path(file.relative_path))
        {
            return Err(DossierError::Reference);
        }

        // Choose groups before batching so every vN can reference its release.
        // The target's group always fits in the summary.
        let eligible_keys = std::iter::once(target.release_key)
            .chain(
                videos
                    .iter()
                    .map(|file| file.release_key)
                    .filter(|&key| key != target.release_key)
                    .collect::<BTreeSet<_>>(),
            )
            .take(12)
            .collect::<BTreeSet<_>>();
        let release_keys: BTreeMap<_, _> = eligible_keys
            .iter()
            .enumerate()
            .map(|(index, &key)| (key, format!("r{index}")))
            .collect();
        let mut release_facts: BTreeMap<&str, (&str, ReleaseFacts)> = BTreeMap::new();
        let mut all_episodes = BTreeSet::new();
        for file in &videos {
            let episodes = file
                .parsed
                .episode_numbers
                .iter()
                .copied()
                .chain(file.parsed.absolute_episode);
            all_episodes.extend(episodes.clone());
            if eligible_keys.contains(file.release_key) {
                let (_, facts) = release_facts
                    .entry(file.release_key)
                    .or_insert_with(|| (file.release_label, ReleaseFacts::default()));
                facts.sizes.push(file.size_bytes);
                if file.parsed.special_kind.is_some() {
                    facts.special_count += 1;
                } else {
                    facts.episodes.extend(episodes);
                }
            }
        }

        let mut envelope = self.server_envelope;
        envelope.files.clear();
        envelope.candidates.clear();
        let mut batch = Vec::new();
        for (index, file) in std::iter::once(target)
            .chain(videos.iter().copied().filter(|file| {
                self.folder_scope
                    && file.relative_path != target.relative_path
                    && eligible_keys.contains(file.release_key)
            }))
            .take(64)
            .enumerate()
        {
            let file_ref = format!("v{index}");
            envelope
                .files
                .insert(file_ref.clone(), file.relative_path.to_owned());
            batch.push(BatchFile {
                file_ref,
                name: file.name().to_owned(),
                release_key: release_keys[file.release_key].clone(),
            });
        }

        let mut components = directory.rsplit('/').filter(|part| !part.is_empty());
        let folder_name = components.next().unwrap_or_default();
        let mut parents: Vec<_> = components.take(8).map(str::to_owned).collect();
        parents.reverse();
        let sample = sample_sixteen(&videos);
        let candidate_count = self.candidates.len();
        let clear_discarded = |key: &mut Option<String>| {
            if key
                .as_deref()
                .and_then(|key| key.strip_prefix('c'))
                .and_then(|number| number.parse::<usize>().ok())
                .is_some_and(|number| number > 8 && number <= candidate_count)
            {
                *key = None;
            }
        };
        let mut attempt = self.deterministic_attempt;
        clear_discarded(&mut attempt.heuristic_leader_key);
        let has_internal_neighbors = !envelope.neighbors.is_empty();
        if has_internal_neighbors && envelope.neighbors.len() != self.known_neighbors.len() {
            return Err(DossierError::Reference);
        }
        let mut internal_neighbors = std::mem::take(&mut envelope.neighbors).into_iter();
        let mut neighbors = Vec::with_capacity(self.known_neighbors.len());
        for mut neighbor in self.known_neighbors {
            let mut internal = internal_neighbors.next();
            clear_discarded(&mut neighbor.candidate_key);
            if let Some(internal) = &mut internal {
                internal.candidate_key.clone_from(&neighbor.candidate_key);
            }
            // Select by the same fields and text that order the final payload.
            let mut projection =
                serde_json::to_value(&neighbor).map_err(|_| DossierError::Schema)?;
            redactor.apply(&mut projection, "known_neighbors");
            let order = ["relation", "folder_name", "title"]
                .map(|key| projection[key].as_str().unwrap_or_default().to_owned());
            neighbors.push((order, neighbor, internal));
        }
        neighbors.sort_by(|a, b| a.0.cmp(&b.0));
        neighbors.truncate(10);
        let mut known_neighbors = Vec::with_capacity(neighbors.len());
        for (_, neighbor, internal) in neighbors {
            known_neighbors.push(neighbor);
            envelope.neighbors.extend(internal);
        }

        let candidates = self
            .candidates
            .into_iter()
            .take(8)
            .enumerate()
            .map(|(i, (mut candidate, ids))| {
                candidate.key = format!("c{}", i + 1);
                envelope.candidates.insert(candidate.key.clone(), ids);
                candidate
            })
            .collect();
        let releases = release_facts
            .into_iter()
            .map(|(key, (label, mut facts))| Release {
                release_key: release_keys[key].clone(),
                label: label.to_owned(),
                video_count: facts.sizes.len() as u64,
                regular_episodes: facts.episodes.into_iter().take(500).collect(),
                special_or_overflow_files: facts.special_count,
                median_size_bytes: median(&mut facts.sizes),
            })
            .collect();

        let draft = DossierDraft {
            level: 0,
            scope: if self.folder_scope { "folder" } else { "file" }.into(),
            facet_hint: self.facet_hint,
            subject: Subject {
                relative_dir: directory.to_owned(),
                target_file: target.name().to_owned(),
                parsed: target.parsed.clone(),
                file_size_bytes: target.size_bytes,
                sidecar_subtitles: limited_names(self.sidecar_subtitles, 16),
            },
            folder_context: FolderContext {
                parent_folders: parents,
                folder_name: folder_name.to_owned(),
                sibling_folders: limited_names(self.sibling_folders, 16),
                total_video_files: videos.len() as u64,
                unique_episode_numbers: all_episodes.into_iter().take(500).collect(),
                releases,
                duration_summary: None,
                file_sample: sample.clone(),
                batch_files: batch,
            },
            known_neighbors,
            deterministic_attempt: attempt,
            candidates,
            probe: None,
            subtitle_excerpt: None,
            frames: None,
        };
        Dossier::build(draft, envelope, redactor, Some(&sample))
    }
}

fn limited_names(names: Vec<String>, limit: usize) -> Vec<String> {
    names
        .into_iter()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .take(limit)
        .collect()
}

pub fn relative_path(path: &str) -> bool {
    !path.contains(['\\', ':', '\0'])
        && path.split('/').all(|part| !matches!(part, "" | "." | ".."))
}

fn sorted_videos<'a>(files: &'a [ScanVideo<'a>]) -> Vec<&'a ScanVideo<'a>> {
    let mut videos: Vec<_> = files.iter().collect();
    videos.sort_unstable_by_key(|file| file.relative_path);
    videos.dedup_by_key(|file| file.relative_path);
    videos
}

fn median(sizes: &mut [u64]) -> u64 {
    let middle = sizes.len() / 2;
    let even = sizes.len().is_multiple_of(2);
    let (lower, upper, _) = sizes.select_nth_unstable(middle);
    if even {
        // Even lengths average their two middle values without overflow.
        if let Some(&lower) = lower.iter().max() {
            return lower.midpoint(*upper);
        }
    }
    *upper
}

/// Sample pre-existing scan facts in the §5.1 order. All candidates share the
/// denominator, so integer distance orders them without floating-point ties.
fn sample_sixteen(videos: &[&ScanVideo<'_>]) -> Vec<String> {
    let mut sizes: Vec<_> = videos.iter().map(|file| file.size_bytes).collect();
    if sizes.is_empty() {
        return Vec::new();
    }
    let middle = sizes.len() / 2;
    let even = sizes.len().is_multiple_of(2);
    let (lower, upper, _) = sizes.select_nth_unstable(middle);
    let upper = u128::from(*upper);
    let median_twice = if even {
        upper + lower.iter().max().copied().map(u128::from).unwrap_or(upper)
    } else {
        upper * 2
    };
    let distance = |file: &ScanVideo<'_>| (u128::from(file.size_bytes) * 2).abs_diff(median_twice);
    let mut anomalies: Vec<_> = videos
        .iter()
        .copied()
        .filter(|file| distance(file) != 0 || file.parsed.special_kind.is_some())
        .collect();
    anomalies.sort_unstable_by_key(|file| {
        (
            Reverse(distance(file)),
            Reverse(file.parsed.special_kind.is_some()),
            file.name(),
        )
    });
    let mut selected = BTreeSet::new();
    videos
        .iter()
        .take(6)
        .copied()
        .chain(anomalies.into_iter().take(6))
        .chain(videos.iter().skip(videos.len().saturating_sub(4)).copied())
        .chain(videos.iter().copied())
        .filter(|file| selected.insert(file.relative_path))
        .take(16)
        .map(|file| file.name().to_owned())
        .collect()
}
