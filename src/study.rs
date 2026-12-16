use crate::i18n::tr;
use std::cmp::Ordering;

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct SeriesKey {
    pub study: String,
    pub series: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum TimestampKind {
    Acquisition,
    Series,
    Study,
}

impl TimestampKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Acquisition => tr("Дата и время съёмки", "Acquisition date and time"),
            Self::Series => tr("Дата и время серии", "Series date and time"),
            Self::Study => tr("Дата и время исследования", "Study date and time"),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Timestamp {
    pub date: String,
    pub time: Option<String>,
    pub offset: Option<String>,
    pub kind: TimestampKind,
}

impl Timestamp {
    pub fn new(date: &str, time: Option<&str>, kind: TimestampKind) -> Option<Self> {
        Some(Self {
            date: parse_date(date)?,
            time: time.and_then(parse_time),
            offset: None,
            kind,
        })
    }

    pub fn acquisition(value: &str) -> Option<Self> {
        if !value.is_ascii() {
            return None;
        }
        let offset_pos = value.bytes().position(|c| matches!(c, b'+' | b'-'));
        let (datetime, offset) =
            offset_pos.map_or((value, None), |pos| (&value[..pos], Some(&value[pos..])));
        let date = datetime.get(..8)?;
        let time = datetime.get(8..)?;
        let mut result = Self::new(
            date,
            (!time.is_empty()).then_some(time),
            TimestampKind::Acquisition,
        )?;
        result.offset = offset
            .filter(|offset| offset.len() == 5 && offset[1..].bytes().all(|x| x.is_ascii_digit()))
            .map(str::to_owned);
        Some(result)
    }

    pub fn compare_local(&self, other: &Self) -> Ordering {
        self.date
            .cmp(&other.date)
            .then_with(|| self.time.as_deref().cmp(&other.time.as_deref()))
    }

    pub fn should_replace(&self, old: &Self) -> bool {
        self.kind < old.kind
            || (self.kind == old.kind
                && (self.date < old.date
                    || self.date == old.date
                        && match (&self.time, &old.time) {
                            (Some(a), Some(b)) => a < b,
                            (Some(_), None) => true,
                            _ => false,
                        }))
    }

    pub fn readable_time(&self) -> Option<String> {
        let time = self.time.as_ref()?;
        let mut display = time.as_bytes()[..time.len().min(6)]
            .chunks(2)
            .map(|part| std::str::from_utf8(part).unwrap_or_default())
            .collect::<Vec<_>>()
            .join(":");
        if time.len() > 6 {
            display.push_str(&time[6..]);
        }
        if let Some(offset) = &self.offset {
            display.push_str(&format!(" {offset}"));
        }
        Some(display)
    }
}

pub fn parse_date(value: &str) -> Option<String> {
    let value = value.trim();
    if !value.is_ascii() {
        return None;
    }
    let digits = match value.as_bytes() {
        [_, _, _, _, b'-', _, _, b'-', _, _] => {
            format!("{}{}{}", &value[..4], &value[5..7], &value[8..])
        }
        [_, _, b'.', _, _, b'.', _, _, _, _] => {
            format!("{}{}{}", &value[6..], &value[3..5], &value[..2])
        }
        value if value.len() == 8 => std::str::from_utf8(value).ok()?.to_owned(),
        _ => return None,
    };
    if !digits.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let year: u32 = digits[..4].parse().ok()?;
    let month: usize = digits[4..6].parse().ok()?;
    let day: u32 = digits[6..].parse().ok()?;
    let feb = if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) {
        29
    } else {
        28
    };
    let days = [31, feb, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    (year > 0 && (1..=12).contains(&month) && (1..=days[month - 1]).contains(&day))
        .then_some(digits)
}

pub fn parse_time(value: &str) -> Option<String> {
    let value = value.trim();
    if !value.is_ascii() {
        return None;
    }
    let (time, fraction) = value
        .split_once('.')
        .map_or((value, ""), |(time, fraction)| (time, fraction));
    let time = match time.as_bytes() {
        [_, _, b':', _, _] => format!("{}{}", &time[..2], &time[3..5]),
        [_, _, b':', _, _, b':', _, _] => format!("{}{}{}", &time[..2], &time[3..5], &time[6..8]),
        _ => time.to_owned(),
    };
    if !matches!(time.len(), 2 | 4 | 6)
        || !time.bytes().all(|c| c.is_ascii_digit())
        || (!fraction.is_empty()
            && (time.len() != 6
                || fraction.len() > 6
                || !fraction.bytes().all(|c| c.is_ascii_digit())))
    {
        return None;
    }
    let hour: u8 = time[..2].parse().ok()?;
    let minute: u8 = time.get(2..4).unwrap_or("0").parse().ok()?;
    let second: u8 = time.get(4..6).unwrap_or("0").parse().ok()?;
    if hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    Some(if fraction.is_empty() {
        time
    } else {
        format!("{time}.{fraction}")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn acquisition_preserves_precision_and_offset() {
        let stamp = Timestamp::acquisition("20240229153456.35+0300").unwrap();
        assert_eq!(stamp.date, "20240229");
        assert_eq!(stamp.readable_time().as_deref(), Some("15:34:56.35 +0300"));
        assert!(Timestamp::acquisition("20230229153456").is_none());
        assert_eq!(parse_date("29.02.2024").as_deref(), Some("20240229"));
    }
}
