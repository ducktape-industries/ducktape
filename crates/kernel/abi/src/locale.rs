//! The language a reader is spoken to in: the reader's languages, most wanted first, matched against
//! the ones a speaker is written in, decided here once for a node, a pack, a program, a view and an app.

pub fn pick<'a>(wanted: &[String], written_in: &'a str, offered: &[&'a str]) -> &'a str {
    let languages = || std::iter::once(written_in).chain(offered.iter().copied());
    for tag in wanted {
        if let Some(same) = languages().find(|language| language.eq_ignore_ascii_case(tag)) {
            return same;
        }
        let wanted_language = primary(tag);
        let same_language =
            languages().find(|language| primary(language).eq_ignore_ascii_case(wanted_language));
        if let Some(near) = same_language {
            return near;
        }
    }
    written_in
}

fn primary(tag: &str) -> &str {
    tag.split(['-', '_']).next().unwrap_or(tag)
}

#[cfg(test)]
mod tests {
    use super::pick;

    fn tags(list: &[&str]) -> Vec<String> {
        list.iter().map(|tag| tag.to_string()).collect()
    }

    #[test]
    fn a_reader_who_never_said_is_spoken_to_as_written() {
        assert_eq!(pick(&[], "ko", &["en"]), "ko");
    }

    #[test]
    fn the_first_language_of_the_reader_the_speaker_offers_wins() {
        assert_eq!(pick(&tags(&["fr", "en-US", "ko"]), "ko", &["en"]), "en");
    }

    #[test]
    fn a_region_reads_its_language() {
        assert_eq!(pick(&tags(&["ko-KR"]), "en", &["ko"]), "ko");
        assert_eq!(pick(&tags(&["ko"]), "en", &["ko-KR"]), "ko-KR");
    }

    #[test]
    fn the_same_tag_beats_the_same_language() {
        assert_eq!(pick(&tags(&["pt-BR"]), "en", &["pt-PT", "pt-BR"]), "pt-BR");
        assert_eq!(pick(&tags(&["KO-kr"]), "en", &["ko-KR"]), "ko-KR");
    }

    #[test]
    fn languages_the_speaker_does_not_offer_read_as_written() {
        assert_eq!(pick(&tags(&["fr", "de"]), "ko", &["en"]), "ko");
    }
}
