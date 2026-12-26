use std::ffi::CString;
use std::mem::MaybeUninit;
use std::time::{Duration, SystemTime};

/// The local time, from the C library: it knows the time zone, and notices when that changes.
#[derive(Debug, Clone)]
pub struct LocalTime {
    fields: libc::tm,
    /// Since the second began
    part: Duration,
}

unsafe extern "C" {
    fn tzset();
}

impl LocalTime {
    pub fn now() -> Self {
        // SAFETY: it only reads the environment, which nothing changes here, and the files with the time zones.
        unsafe { tzset() };
        let since = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default();
        Self::new(since, libc::localtime_r)
    }

    /// The time in Greenwich, so long after the start of 1970.
    pub fn utc(since: Duration) -> Self {
        Self::new(since, libc::gmtime_r)
    }

    fn new(
        since: Duration,
        convert: unsafe extern "C" fn(*const libc::time_t, *mut libc::tm) -> *mut libc::tm,
    ) -> Self {
        let seconds = libc::time_t::try_from(since.as_secs()).unwrap_or(0);
        let mut fields = MaybeUninit::<libc::tm>::zeroed();
        // SAFETY: zeros are a valid tm, and both functions only write one. They change nothing when they fail.
        let fields = unsafe {
            convert(&raw const seconds, fields.as_mut_ptr());
            fields.assume_init()
        };
        Self {
            fields,
            part: Duration::from_nanos(since.subsec_nanos().into()),
        }
    }

    /// Appends it in a format of strftime.
    pub fn format(&self, format: &str, out: &mut String) {
        let mut text = [0u8; 1024];
        let length = CString::new(format).map_or(0, |format| {
            // SAFETY: the buffer is as long as it says, the format ends with a zero, and all fields are valid. The name
            // of the zone in them is null or a string that the C library never frees.
            unsafe {
                libc::strftime(
                    text.as_mut_ptr().cast(),
                    text.len(),
                    format.as_ptr(),
                    &raw const self.fields,
                )
            }
        });
        match text.get(..length) {
            Some(text) if length > 0 => out.push_str(&String::from_utf8_lossy(text)),
            // Too long
            _ => out.push_str(format),
        }
    }

    #[must_use]
    pub fn until_next_second(&self) -> Duration {
        Duration::from_secs(1).saturating_sub(self.part)
    }

    #[must_use]
    pub fn until_next_minute(&self) -> Duration {
        let seconds = u64::try_from(59 - self.fields.tm_sec).unwrap_or(0);
        self.until_next_second() + Duration::from_secs(seconds)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_the_time_of_date() {
        let format = "%Y-%m-%d %H:%M %Z";
        let date = || {
            let mut date = std::process::Command::new("date");
            let output = date.arg(format!("+{format}")).output().unwrap();
            String::from_utf8(output.stdout).unwrap()
        };
        let (before, mut now) = (date(), String::new());
        LocalTime::now().format(format, &mut now);
        assert!([before, date()].iter().any(|d| d.trim() == now), "{now}");
    }

    #[test]
    fn formats() {
        let at = |format: &str| {
            let mut out = String::from("> ");
            LocalTime::utc(Duration::from_secs(1_798_275_907)).format(format, &mut out);
            out
        };
        assert_eq!(at("%A, %-d %B – ü"), "> Saturday, 26 December – ü");
        assert_eq!(at(""), "> ");
        assert_eq!(at(&"x".repeat(2000)).len(), 2002);
        assert_eq!(at("a\0b"), "> a\0b");
    }
}
