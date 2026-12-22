//! Every command line of one binary that this repository's Markdown shows, out of its shell samples
//! and its inline code, for a test to hold against that binary's own parser.
use std::path::Path;

/// One command line as a document writes it, its program's name left out.
#[derive(Debug, PartialEq, Eq)]
pub struct Written {
    pub at: String,
    pub words: Vec<String>,
    pub place: Place,
}

/// Where a document writes it: a sample is copied whole, a mention may leave its arguments out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    Sample,
    Mention,
}

/// A fenced block of a document: its language, the line it opens on and its text.
pub struct Block {
    pub at: String,
    pub language: String,
    pub text: String,
}

/// A document split into its fenced blocks and its paragraphs of prose.
struct Read {
    blocks: Vec<(usize, String, String)>,
    prose: Vec<(usize, String)>,
}

pub fn of(binary: &str) -> Vec<Written> {
    documents()
        .iter()
        .flat_map(|(name, text)| in_document(binary, name, text))
        .collect()
}

pub fn blocks() -> Vec<Block> {
    documents()
        .iter()
        .flat_map(|(name, text)| {
            read(text)
                .blocks
                .into_iter()
                .map(|(line, language, text)| Block {
                    at: format!("{name}:{line}"),
                    language,
                    text,
                })
                .collect::<Vec<_>>()
        })
        .collect()
}

pub fn stands_in(word: &str) -> bool {
    let named = word.contains(['<', '$', '…']);
    let shouted = word.chars().all(|c| c.is_ascii_uppercase() || c == '_');
    named || shouted
}

fn in_document(binary: &str, name: &str, text: &str) -> Vec<Written> {
    let read = read(text);
    let samples = read
        .blocks
        .into_iter()
        .filter(|(_, language, _)| matches!(language.as_str(), "sh" | "bash"))
        .flat_map(|(line, _, text)| lines_of(&text, line + 1, Place::Sample));
    let mentions = read.prose.into_iter().flat_map(|(line, paragraph)| {
        spans(&paragraph)
            .into_iter()
            .flat_map(|(below, span)| lines_of(&span, line + below, Place::Mention))
            .collect::<Vec<_>>()
    });
    samples
        .chain(mentions)
        .filter_map(|(line, words, place)| {
            Some(Written {
                at: format!("{name}:{line}"),
                words: arguments(binary, words)?,
                place,
            })
        })
        .collect()
}

fn documents() -> Vec<(String, String)> {
    let root = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."));
    let mut found = Vec::new();
    markdown(root, root, &mut found);
    found.sort();
    found
}

fn markdown(root: &Path, folder: &Path, found: &mut Vec<(String, String)>) {
    for entry in std::fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let not_ours = matches!(name.as_str(), "vendor" | "target") || name.starts_with('.');
        if not_ours || path.is_symlink() {
            continue;
        }
        if path.is_dir() {
            markdown(root, &path, found);
        } else if name.ends_with(".md") {
            let within = path.strip_prefix(root).unwrap().display().to_string();
            found.push((within, std::fs::read_to_string(&path).unwrap()));
        }
    }
}

fn read(text: &str) -> Read {
    let mut blocks: Vec<(usize, String, String)> = Vec::new();
    let mut prose: Vec<(usize, String)> = vec![(1, String::new())];
    let mut fenced = false;
    for (index, line) in text.lines().enumerate() {
        let number = index + 1;
        let fence = line.trim_start().strip_prefix("```");
        match (fenced, fence) {
            (false, Some(language)) => {
                blocks.push((number, language.trim().to_owned(), String::new()));
                fenced = true;
            }
            (true, Some(_)) => {
                prose.push((number + 1, String::new()));
                fenced = false;
            }
            (true, None) => {
                let (_, _, text) = blocks.last_mut().unwrap();
                text.push_str(line);
                text.push('\n');
            }
            (false, None) if line.trim().is_empty() => prose.push((number + 1, String::new())),
            (false, None) => {
                let (_, paragraph) = prose.last_mut().unwrap();
                paragraph.push_str(line);
                paragraph.push('\n');
            }
        }
    }
    Read { blocks, prose }
}

fn spans(paragraph: &str) -> Vec<(usize, String)> {
    let mut line = 0;
    let mut spans = Vec::new();
    for (index, piece) in paragraph.split('`').enumerate() {
        if index % 2 == 1 {
            let words: Vec<&str> = piece.split_whitespace().collect();
            spans.push((line, words.join(" ")));
        }
        line += piece.matches('\n').count();
    }
    spans
}

fn arguments(binary: &str, words: Vec<String>) -> Option<Vec<String>> {
    let set = |word: &String| {
        word.split_once('=')
            .is_some_and(|(name, _)| !name.is_empty() && !name.contains(['-', '/', '<']))
    };
    let words: Vec<String> = words.into_iter().skip_while(set).collect();
    let named = |word: &String| word == binary || word.ends_with(&format!("/{binary}"));
    let called = words.iter().enumerate().position(|(index, word)| {
        let begins = index == 0 || words[index - 1] == "--";
        begins && named(word)
    })?;
    Some(words[called + 1..].to_vec())
}

fn lines_of(text: &str, first: usize, place: Place) -> Vec<(usize, Vec<String>, Place)> {
    let mut shell = Shell::over(text);
    shell.split();
    shell
        .commands
        .into_iter()
        .flat_map(|(line, words)| {
            each_choice(words)
                .into_iter()
                .map(move |words| (first + line, words, place))
        })
        .collect()
}

fn each_choice(words: Vec<String>) -> Vec<Vec<String>> {
    let mut lines = vec![Vec::new()];
    for word in words {
        let choices: Vec<&str> = match word.contains(['{', '"', ' ']) {
            true => vec![&word],
            false => word.split('|').collect(),
        };
        lines = choices
            .iter()
            .flat_map(|choice| {
                lines.iter().map(move |line: &Vec<String>| {
                    let mut line = line.clone();
                    line.push((*choice).to_owned());
                    line
                })
            })
            .collect();
    }
    lines
}

/// The commands of a shell text: split into words as a shell splits them, `<name>` a word's own.
struct Shell {
    text: Vec<char>,
    at: usize,
    line: usize,
    began: usize,
    word: Option<String>,
    words: Vec<String>,
    commands: Vec<(usize, Vec<String>)>,
    redirected: bool,
    here: Option<String>,
}

impl Shell {
    fn over(text: &str) -> Shell {
        Shell {
            text: text.chars().collect(),
            at: 0,
            line: 0,
            began: 0,
            word: None,
            words: Vec::new(),
            commands: Vec::new(),
            redirected: false,
            here: None,
        }
    }

    fn split(&mut self) {
        while let Some(c) = self.next() {
            match c {
                '\\' => self.escaped(),
                '\'' => self.quoted('\''),
                '"' => self.quoted('"'),
                '#' if self.word.is_none() => self.comment(),
                '<' => self.opened(),
                '>' => self.redirect(),
                '|' if self.within_a_word() => self.push('|'),
                '|' | '&' | ';' | '(' | ')' => self.end_command(),
                '\n' => self.end_line(),
                '[' | ']' => {}
                c if c.is_whitespace() => self.end_word(),
                c => self.push(c),
            }
        }
        self.end_command();
    }

    fn next(&mut self) -> Option<char> {
        let c = self.text.get(self.at).copied()?;
        self.at += 1;
        self.line += usize::from(c == '\n');
        Some(c)
    }

    fn peek(&self) -> Option<char> {
        self.text.get(self.at).copied()
    }

    fn push(&mut self, c: char) {
        self.word.get_or_insert_default().push(c);
    }

    fn within_a_word(&self) -> bool {
        let follows = self.peek().is_some_and(|c| !c.is_whitespace() && c != '|');
        self.word.is_some() && follows
    }

    fn escaped(&mut self) {
        match self.next() {
            Some('\n') | None => {}
            Some(c) => self.push(c),
        }
    }

    fn quoted(&mut self, quote: char) {
        self.word.get_or_insert_default();
        while let Some(c) = self.next() {
            let escapes = quote == '"' && c == '\\';
            match c {
                c if c == quote => return,
                _ if escapes => {
                    let Some(c) = self.next() else {
                        return;
                    };
                    self.push(c);
                }
                c => self.push(c),
            }
        }
    }

    fn comment(&mut self) {
        while self.peek().is_some_and(|c| c != '\n') {
            self.at += 1;
        }
    }

    fn opened(&mut self) {
        let rest: String = self.text[self.at..]
            .iter()
            .take_while(|c| **c != '\n')
            .collect();
        let name = rest
            .split_once('>')
            .map(|(name, _)| name)
            .filter(|name| name.starts_with(|c: char| c.is_alphanumeric()));
        if let Some(name) = name {
            self.at += name.chars().count() + 1;
            let word = self.word.get_or_insert_default();
            word.push('<');
            word.push_str(name);
            word.push('>');
            return;
        }
        let here_string = rest.starts_with("<<");
        let here_text = rest.strip_prefix('<').filter(|_| !here_string);
        if let Some(rest) = here_text {
            let ends: String = rest
                .trim_start_matches(['\'', '"', '-'])
                .chars()
                .take_while(|c| c.is_alphanumeric())
                .collect();
            self.here = Some(ends);
        }
        self.at += rest.chars().take_while(|c| *c == '<').count();
        self.redirect();
    }

    fn redirect(&mut self) {
        let numbered = (self.word.as_ref()).is_some_and(|word| word.parse::<u8>().is_ok());
        if numbered {
            self.word = None;
        }
        self.end_word();
        while self.peek().is_some_and(|c| matches!(c, '>' | '&' | ' ')) {
            self.at += 1;
        }
        self.redirected = true;
    }

    fn end_word(&mut self) {
        let Some(word) = self.word.take() else {
            return;
        };
        let to_a_file = std::mem::take(&mut self.redirected);
        let elided = matches!(word.as_str(), "…" | "...");
        if !to_a_file && !elided {
            self.words.push(word);
        }
    }

    fn end_command(&mut self) {
        self.end_word();
        self.redirected = false;
        let words = std::mem::take(&mut self.words);
        if !words.is_empty() {
            self.commands.push((self.began, words));
        }
        self.began = self.line;
    }

    fn end_line(&mut self) {
        self.end_command();
        let Some(ends) = self.here.take() else {
            return;
        };
        let mut line = String::new();
        while let Some(c) = self.next() {
            if c != '\n' {
                line.push(c);
                continue;
            }
            if line.trim() == ends {
                break;
            }
            line.clear();
        }
        self.began = self.line;
    }
}

#[test]
fn a_document_gives_up_each_command_it_shows_and_nothing_else() {
    let text = "Run `ducktape vote open|close`, or `ducktape\nop <program>\n'<json>' --land`; \
                `ln -sf ducktape x` is none.\n\n\
                ```sh\n\
                printf '%s\\n' \"$pw\" | A=1 ducktape --workspace W \\\n  status   # ducktape logs\n\
                kubectl exec found -- ducktape identity --create > key 2>&1\n\
                w=$(ducktape wallet new chief)\n\
                python3 - <<'PY'\n\
                ducktape nothing\n\
                PY\n\
                ducktape op a/b \"{\\\"at\\\": \\\"$ROOM\\\"}\" --land\n\
                ```\n\
                ```toml\n\
                ducktape = 1\n\
                ```\n";
    let written: Vec<(String, String, Place)> = in_document("ducktape", "a.md", text)
        .into_iter()
        .map(|written| (written.at, written.words.join(" "), written.place))
        .collect();
    let told: Vec<(&str, &str, Place)> = written
        .iter()
        .map(|(at, words, place)| (at.as_str(), words.as_str(), *place))
        .collect();
    assert_eq!(
        told,
        [
            ("a.md:6", "--workspace W status", Place::Sample),
            ("a.md:8", "identity --create", Place::Sample),
            ("a.md:9", "wallet new chief", Place::Sample),
            (
                "a.md:13",
                "op a/b {\"at\": \"$ROOM\"} --land",
                Place::Sample
            ),
            ("a.md:1", "vote open", Place::Mention),
            ("a.md:1", "vote close", Place::Mention),
            ("a.md:1", "op <program> <json> --land", Place::Mention),
        ]
    );
}
