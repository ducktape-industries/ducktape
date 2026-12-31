use std::fmt::Write as _;
use std::io::IsTerminal as _;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use arc_swap::ArcSwapOption;

use tracing::field::{Field, Visit};
use tracing::{Level, Subscriber};
use tracing_subscriber::fmt::format::Writer;
use tracing_subscriber::fmt::time::{FormatTime as _, SystemTime};
use tracing_subscriber::fmt::writer::MakeWriterExt as _;
use tracing_subscriber::layer::{Context, Layer, SubscriberExt as _};
use tracing_subscriber::registry::LookupSpan;
use tracing_subscriber::util::SubscriberInitExt as _;
use tracing_subscriber::{EnvFilter, Registry, reload};

use crate::DEFAULT_LOG;

pub const RING: usize = 4096;

type Filter = reload::Handle<EnvFilter, Registry>;

static LOGS: OnceLock<Result<Logs, String>> = OnceLock::new();

#[derive(Clone)]
pub struct Logs {
    ring: Arc<Lines>,
    filter: Filter,
}

struct Lines {
    slots: Box<[ArcSwapOption<Line>]>,
    next: AtomicU64,
}

struct Line {
    at: u64,
    text: String,
}

impl Logs {
    pub fn install(named: Option<&str>) -> Result<Logs, String> {
        let logs = LOGS.get_or_init(|| Logs::installed(named)).clone()?;
        logs.retune(named.unwrap_or(DEFAULT_LOG))?;
        Ok(logs)
    }

    fn installed(named: Option<&str>) -> Result<Logs, String> {
        let directives = named.unwrap_or(DEFAULT_LOG);
        let filter = EnvFilter::try_new(directives).map_err(|error| error.to_string())?;
        let (filter, handle) = reload::Layer::new(filter);
        let ring = Arc::new(Lines {
            slots: (0..RING).map(|_| ArcSwapOption::empty()).collect(),
            next: AtomicU64::new(0),
        });
        let logs = Logs {
            ring: ring.clone(),
            filter: handle,
        };
        let is_a_terminal = std::io::stderr().is_terminal();
        let stderr = std::io::stderr.with_max_level(told_of(named, is_a_terminal));
        let mut told = tracing_subscriber::fmt::layer().with_writer(stderr);
        if !is_a_terminal {
            told.set_ansi(false);
        }
        tracing_subscriber::registry()
            .with(filter)
            .with(told)
            .with(Ring { ring })
            .try_init()
            .map_err(|error| error.to_string())?;
        if let Some(why) = crate::mac_app::UNANSWERED.get() {
            tracing::warn!(
                target: "ducktape::node",
                event = "app_unmade",
                why,
                "macOS asks whether this build may reach the devices beside it, and asks again of the next one"
            );
        }
        if let Some(why) = crate::inherited::WHY_UNREAPED.get() {
            tracing::warn!(
                target: "ducktape::core",
                event = "inherited_unreaped",
                why,
                "what the program before this one started is not waited for: each stays in the process table once it ends, until this process ends"
            );
        }
        Ok(logs)
    }

    /// The log this process keeps, once it keeps one.
    pub fn kept() -> Option<Logs> {
        LOGS.get()?.clone().ok()
    }

    pub fn lines(&self) -> Vec<String> {
        let end = self.ring.next.load(Ordering::Acquire);
        let start = end.saturating_sub(RING as u64);
        let mut kept: Vec<Arc<Line>> = self
            .ring
            .slots
            .iter()
            .filter_map(ArcSwapOption::load_full)
            .filter(|line| (start..end).contains(&line.at))
            .collect();
        kept.sort_unstable_by_key(|line| line.at);
        kept.iter().map(|line| line.text.clone()).collect()
    }

    pub fn retune(&self, directives: &str) -> Result<(), String> {
        let filter = EnvFilter::try_new(directives).map_err(|error| error.to_string())?;
        self.filter
            .reload(filter)
            .map_err(|error| error.to_string())
    }
}

/// A person at a terminal who named no filter reads warnings alone there. The ring keeps every line.
fn told_of(named: Option<&str>, is_a_terminal: bool) -> Level {
    match (named, is_a_terminal) {
        (None, true) => Level::WARN,
        _ => Level::TRACE,
    }
}

struct Ring {
    ring: Arc<Lines>,
}

impl<S> Layer<S> for Ring
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    fn on_event(&self, event: &tracing::Event<'_>, _: Context<'_, S>) {
        let metadata = event.metadata();
        let mut line = String::new();
        let _ = SystemTime.format_time(&mut Writer::new(&mut line));
        let _ = write!(line, " {} {}", metadata.level(), metadata.target());
        event.record(&mut Fields(&mut line));
        let at = self.ring.next.fetch_add(1, Ordering::AcqRel);
        let slot = &self.ring.slots[(at % RING as u64) as usize];
        slot.store(Some(Arc::new(Line { at, text: line })));
    }
}

struct Fields<'a>(&'a mut String);

impl Visit for Fields<'_> {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        let is_the_message = field.name() == "message";
        if is_the_message {
            let _ = write!(self.0, " {value:?}");
            return;
        }
        let _ = write!(self.0, " {}={value:?}", field.name());
    }
}

#[cfg(test)]
mod tests {
    use tracing_subscriber::layer::SubscriberExt as _;

    use super::{Arc, ArcSwapOption, AtomicU64, Level, Lines, Ring, told_of};

    #[test]
    fn a_kept_line_says_when_it_was_written() {
        let ring = Arc::new(Lines {
            slots: [ArcSwapOption::empty()].into(),
            next: AtomicU64::new(0),
        });
        let keeping = tracing_subscriber::registry().with(Ring { ring: ring.clone() });
        tracing::subscriber::with_default(keeping, || {
            tracing::warn!(target: "ducktape::halo", event = "link_lost", "a link was lost");
        });
        let line = ring.slots[0].load_full().unwrap().text.clone();
        let (at, said) = line.split_once(' ').unwrap();
        assert!(at.starts_with("20") && at.ends_with('Z'), "{line}");
        assert_eq!(
            said,
            "WARN ducktape::halo a link was lost event=\"link_lost\""
        );
    }

    #[test]
    fn a_terminal_shows_warnings_alone_until_a_filter_is_named() {
        assert_eq!(told_of(None, true), Level::WARN);
        assert_eq!(told_of(Some("info"), true), Level::TRACE);
        assert_eq!(told_of(None, false), Level::TRACE);
    }
}
