//! A run's log: its inputs' git, its command and its host write into one pipe, and each line
//! reaches the log's file beginning with the UTC time its first byte arrived.
use std::fs::File;
use std::io::{self, BufRead, BufReader, PipeWriter, Read, Write};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use tokio::task::JoinHandle;

pub struct Log {
    writer: PipeWriter,
    stamping: JoinHandle<io::Result<()>>,
}

impl Log {
    pub fn create(at: &Path) -> io::Result<Log> {
        let file = File::create(at)?;
        let (reader, writer) = io::pipe()?;
        let stamping = tokio::task::spawn_blocking(move || stamping(reader, file, SystemTime::now));
        Ok(Log { writer, stamping })
    }

    pub fn appended(at: &Path) -> io::Result<Log> {
        let file = File::options().append(true).create(true).open(at)?;
        let (reader, writer) = io::pipe()?;
        let stamping = tokio::task::spawn_blocking(move || stamping(reader, file, SystemTime::now));
        Ok(Log { writer, stamping })
    }

    pub fn output(&self) -> io::Result<PipeWriter> {
        self.writer.try_clone()
    }

    pub fn write(&self, bytes: &[u8]) -> io::Result<()> {
        (&self.writer).write_all(bytes)
    }

    pub fn line(&self, said: &str) -> io::Result<()> {
        (&self.writer).write_all(format!("{said}\n").as_bytes())
    }

    pub async fn closed(self) -> Result<(), String> {
        let Log { writer, stamping } = self;
        drop(writer);
        let stamped = stamping
            .await
            .map_err(|error| format!("the log's writer was lost: {error}"))?;
        stamped.map_err(|error| format!("the log was cut short: {error}"))
    }
}

pub(super) fn stamping(
    reader: impl Read,
    file: impl Write,
    now: impl FnMut() -> SystemTime,
) -> io::Result<()> {
    let mut reader = BufReader::new(reader);
    let stamped = stamped(&mut reader, file, now);
    if stamped.is_err() {
        let _ = io::copy(&mut reader, &mut io::sink());
    }
    stamped
}

fn stamped(
    reader: &mut impl BufRead,
    mut file: impl Write,
    mut now: impl FnMut() -> SystemTime,
) -> io::Result<()> {
    while !reader.fill_buf()?.is_empty() {
        file.write_all(stamp(now()).as_bytes())?;
        copied_line(reader, &mut file)?;
    }
    Ok(())
}

fn copied_line(reader: &mut impl BufRead, file: &mut impl Write) -> io::Result<()> {
    loop {
        let arrived = reader.fill_buf()?;
        let held = arrived.len();
        if held == 0 {
            return Ok(());
        }
        match arrived.iter().position(|byte| *byte == b'\n') {
            Some(end) => {
                file.write_all(&arrived[..=end])?;
                reader.consume(end + 1);
                return Ok(());
            }
            None => {
                file.write_all(arrived)?;
                reader.consume(held);
            }
        }
    }
}

fn stamp(at: SystemTime) -> String {
    let since_epoch = at.duration_since(UNIX_EPOCH).unwrap_or_default();
    let seconds = since_epoch.as_secs();
    let (year, month, day) = civil_date(seconds / 86_400);
    let of_day = seconds % 86_400;
    let (hour, minute, second) = (of_day / 3_600, of_day % 3_600 / 60, of_day % 60);
    let millis = since_epoch.subsec_millis();
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z ")
}

fn civil_date(days_since_epoch: u64) -> (u64, u64, u64) {
    let days = days_since_epoch + 719_468;
    let era = days / 146_097;
    let of_era = days % 146_097;
    let year_of_era = (of_era - of_era / 1_460 + of_era / 36_524 - of_era / 146_096) / 365;
    let of_year = of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_from_march = (5 * of_year + 2) / 153;
    let day = of_year - (153 * month_from_march + 2) / 5 + 1;
    let month = match month_from_march {
        0..=9 => month_from_march + 3,
        _ => month_from_march - 9,
    };
    let in_january_or_february = month <= 2;
    let year = era * 400 + year_of_era + u64::from(in_january_or_february);
    (year, month, day)
}

#[cfg(test)]
pub(crate) fn unstamped(logged: &str) -> String {
    let stamp_bytes = stamp(UNIX_EPOCH).len();
    logged
        .split_inclusive('\n')
        .map(|line| {
            let stamped = line
                .get(..stamp_bytes)
                .is_some_and(|stamp| stamp.ends_with("Z "));
            assert!(stamped, "{line:?} begins with no stamp");
            &line[stamp_bytes..]
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    struct Refusing;

    impl Write for Refusing {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::Error::other("no space left on device"))
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_stamp_is_the_utc_time_to_the_millisecond() {
        let at = |millis: u64| stamp(UNIX_EPOCH + Duration::from_millis(millis));
        assert_eq!(at(0), "1970-01-01T00:00:00.000Z ");
        assert_eq!(at(951_782_400_000), "2000-02-29T00:00:00.000Z ");
        assert_eq!(at(1_700_000_000_123), "2023-11-14T22:13:20.123Z ");
        assert_eq!(at(4_107_542_399_999), "2100-02-28T23:59:59.999Z ");
    }

    #[test]
    fn each_line_is_stamped_as_its_first_byte_arrives_and_a_carriage_return_ends_none() {
        let mut ticks = (0u64..).map(|second| UNIX_EPOCH + Duration::from_secs(second));
        let mut logged = Vec::new();
        let said = &b"fetched 1\rfetched 2\ncompiled\nleft"[..];
        stamping(said, &mut logged, || ticks.next().unwrap()).unwrap();
        assert_eq!(
            String::from_utf8(logged).unwrap(),
            "1970-01-01T00:00:00.000Z fetched 1\rfetched 2\n\
             1970-01-01T00:00:01.000Z compiled\n\
             1970-01-01T00:00:02.000Z left"
        );
    }

    #[test]
    fn a_log_the_disk_refuses_still_drains_what_the_run_writes() {
        let mut said = io::Cursor::new(vec![b'x'; 1 << 20]);
        let refused = stamping(&mut said, Refusing, || UNIX_EPOCH);
        assert!(refused.is_err());
        assert_eq!(said.position(), 1 << 20);
    }

    #[tokio::test]
    async fn every_writer_of_a_log_lands_in_its_file_once_the_log_is_closed() {
        let root = tempfile::tempdir().unwrap();
        let at = root.path().join("log");
        let log = Log::create(&at).unwrap();
        let mut output = log.output().unwrap();
        output.write_all(b"from a child\n").unwrap();
        drop(output);
        log.write(b"from git\n").unwrap();
        log.line("from the host").unwrap();
        log.closed().await.unwrap();
        let logged = std::fs::read_to_string(&at).unwrap();
        assert_eq!(
            unstamped(&logged),
            "from a child\nfrom git\nfrom the host\n"
        );
    }
}
