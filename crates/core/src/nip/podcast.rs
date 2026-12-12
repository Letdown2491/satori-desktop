//! NIP-F4 podcast episodes — tag parsing slice of `src/manifest/podcast.ts`.

#[derive(Clone)]
pub struct PodcastData {
    pub title: String,
    pub image: Option<String>,
    /// Audio enclosure.
    pub url: Option<String>,
    pub published_at: Option<u64>,
    /// Show notes (event content).
    pub notes: String,
}

use nostr::prelude::*;

pub fn parse(ev: &Event) -> Option<PodcastData> {
    let mut d = PodcastData {
        title: String::new(),
        image: None,
        url: None,
        published_at: None,
        notes: ev.content.clone(),
    };
    let (mut audio, mut older): (Option<String>, Option<String>) = (None, None);
    for tag in ev.tags.iter() {
        let parts = tag.as_slice();
        match parts.first().map(String::as_str) {
            Some("title") if parts.len() >= 2 => d.title = parts[1..].join(" "),
            Some("image") if parts.len() >= 2 => d.image = Some(parts[1].clone()),
            // NIP-F4: the episode is `["audio", url, mime?]`, which may
            // repeat; the first is played. `url`, `source` and `enclosure`
            // are what episodes carried before it.
            Some("audio") if parts.len() >= 2 && audio.is_none() => audio = Some(parts[1].clone()),
            Some("url") | Some("source") | Some("enclosure")
                if parts.len() >= 2 && older.is_none() =>
            {
                older = Some(parts[1].clone())
            }
            Some("published_at") if parts.len() >= 2 => {
                d.published_at = parts.get(1).and_then(|v| v.parse().ok())
            }
            _ => {}
        }
    }
    d.url = audio.or(older).filter(|u| !u.is_empty());
    (!d.title.is_empty() || d.url.is_some()).then_some(d)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn episode(tags: &[&[&str]]) -> Event {
        let tags = tags
            .iter()
            .map(|t| Tag::parse(t.iter().copied()).expect("tag"));
        EventBuilder::new(Kind::from(54), "notes")
            .tags(tags)
            .finalize(&Keys::generate())
            .expect("signs")
    }

    #[test]
    fn the_audio_tag_is_the_episode() {
        let ev = episode(&[
            &["title", "#46"],
            &["audio", "https://cdn.example/46.mp3", "audio/mpeg"],
            &["audio", "https://cdn.example/46.ogg"],
            &["url", "https://cdn.example/old.mp3"],
        ]);
        let p = parse(&ev).expect("parses");
        assert_eq!(p.url.as_deref(), Some("https://cdn.example/46.mp3"));
        assert_eq!(p.title, "#46");
    }

    #[test]
    fn older_episodes_still_play() {
        let ev = episode(&[
            &["title", "Old"],
            &["enclosure", "https://cdn.example/old.mp3"],
        ]);
        assert_eq!(
            parse(&ev).and_then(|p| p.url).as_deref(),
            Some("https://cdn.example/old.mp3")
        );
    }
}
