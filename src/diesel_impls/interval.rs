#![cfg(any(feature = "postgres", feature = "sqlite"))]
//! The three counts PostgreSQL holds an interval in, which both backends
//! store, and their conversions from and to [`jiff::Span`].

use core::fmt::{self, Display, Formatter};

use sql_values::postgres::PgInterval;

/// Microseconds in a second.
const MICROSECONDS_PER_SECOND: i64 = 1_000_000;

/// Why a span and an interval could not be converted.
#[derive(Debug, thiserror::Error)]
pub(super) enum IntervalError {
    /// The span holds nanoseconds that do not make a whole microsecond.
    #[error("the span {0} has a sub-microsecond remainder, which an interval cannot hold")]
    SubMicrosecond(jiff::Span),
    /// The interval gives its counts different signs.
    #[error("the interval `{0}` gives its units different signs, which a jiff::Span cannot hold")]
    MixedSigns(IntervalFields),
    /// The interval exceeds what a span holds in one of its units.
    #[error("the interval `{0}` exceeds the range of a jiff::Span")]
    OutOfRange(IntervalFields, #[source] jiff::Error),
    /// PostgreSQL refuses to read the text as an interval.
    #[cfg(feature = "sqlite")]
    #[error("cannot read {text:?} as an interval")]
    Unreadable {
        /// The text read.
        text: String,
        /// Why PostgreSQL refuses it.
        #[source]
        source: sql_values::postgres::IntervalError,
    },
}

/// An interval as PostgreSQL holds it, in months, days and microseconds.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct IntervalFields {
    /// Months, with years folded in.
    pub(super) months: i32,
    /// Days, with weeks folded in.
    pub(super) days: i32,
    /// Every clock unit, in microseconds.
    pub(super) microseconds: i64,
}

impl TryFrom<jiff::Span> for IntervalFields {
    type Error = IntervalError;

    fn try_from(span: jiff::Span) -> Result<Self, Self::Error> {
        let nanoseconds = span.get_nanoseconds();
        if nanoseconds % 1_000 != 0 {
            return Err(IntervalError::SubMicrosecond(span));
        }
        // jiff bounds every unit tightly enough that none of these sums overflows.
        let seconds =
            (i64::from(span.get_hours()) * 60 + span.get_minutes()) * 60 + span.get_seconds();
        Ok(Self {
            months: i32::from(span.get_years()) * 12 + span.get_months(),
            days: span.get_weeks() * 7 + span.get_days(),
            microseconds: seconds * MICROSECONDS_PER_SECOND
                + span.get_milliseconds() * 1_000
                + span.get_microseconds()
                + nanoseconds / 1_000,
        })
    }
}

impl TryFrom<IntervalFields> for jiff::Span {
    type Error = IntervalError;

    fn try_from(fields: IntervalFields) -> Result<Self, Self::Error> {
        let signs = [
            i64::from(fields.months).signum(),
            i64::from(fields.days).signum(),
            fields.microseconds.signum(),
        ];
        if signs.contains(&1) && signs.contains(&-1) {
            return Err(IntervalError::MixedSigns(fields));
        }
        jiff::Span::new()
            .try_months(fields.months)
            .and_then(|span| span.try_days(fields.days))
            .and_then(|span| span.try_microseconds(fields.microseconds))
            .map_err(|source| IntervalError::OutOfRange(fields, source))
    }
}

/// Writes the interval as PostgreSQL prints it under its default
/// `IntervalStyle`, such as `1 year 2 mons 3 days 04:05:06.5` or `-1 days`.
impl Display for IntervalFields {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        PgInterval {
            months: self.months,
            days: self.days,
            microseconds: self.microseconds,
        }
        .fmt(formatter)
    }
}

/// Reads the text as PostgreSQL reads an interval, the form [`Display`]
/// writes and ISO 8601 durations such as `P1DT2H` included.
#[cfg(feature = "sqlite")]
impl core::str::FromStr for IntervalFields {
    type Err = IntervalError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let interval = sql_values::postgres::parse_interval(text).map_err(|source| {
            IntervalError::Unreadable {
                text: text.to_owned(),
                source,
            }
        })?;
        Ok(Self {
            months: interval.months,
            days: interval.days,
            microseconds: interval.microseconds,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fields(months: i32, days: i32, microseconds: i64) -> IntervalFields {
        IntervalFields {
            months,
            days,
            microseconds,
        }
    }

    #[test]
    fn test_span_folds_into_three_counts() {
        let span = jiff::Span::new()
            .years(1)
            .months(2)
            .weeks(1)
            .days(3)
            .hours(4)
            .minutes(5)
            .seconds(6)
            .milliseconds(7)
            .microseconds(8)
            .nanoseconds(9_000);
        assert_eq!(
            IntervalFields::try_from(span).unwrap(),
            fields(14, 10, 14_706_007_017)
        );
        let negative = IntervalFields::try_from(-jiff::Span::new().years(1).hours(1)).unwrap();
        assert_eq!(negative, fields(-12, 0, -3_600_000_000));
    }

    #[test]
    fn test_span_with_a_sub_microsecond_remainder_is_refused() {
        let span = jiff::Span::new().microseconds(1).nanoseconds(1);
        assert!(matches!(
            IntervalFields::try_from(span),
            Err(IntervalError::SubMicrosecond(_))
        ));
        assert!(IntervalFields::try_from(jiff::Span::new().nanoseconds(-2_000)).is_ok());
    }

    #[test]
    fn test_counts_become_a_span_with_exactly_those_units() {
        let span = jiff::Span::try_from(fields(-14, -3, -5)).unwrap();
        assert_eq!(
            span.fieldwise(),
            jiff::Span::new().months(-14).days(-3).microseconds(-5)
        );
    }

    #[test]
    fn test_counts_with_mixed_signs_are_refused() {
        for mixed in [fields(1, -1, 0), fields(0, -1, 1), fields(-1, 0, 1)] {
            assert!(matches!(
                jiff::Span::try_from(mixed),
                Err(IntervalError::MixedSigns(_))
            ));
        }
    }

    #[test]
    fn test_counts_beyond_jiff_are_refused() {
        assert!(matches!(
            jiff::Span::try_from(fields(0, 0, i64::MAX)),
            Err(IntervalError::OutOfRange(..))
        ));
    }

    #[test]
    fn test_display_prints_postgres_output() {
        for (interval, text) in [
            (
                fields(14, 3, 14_706_500_000),
                "1 year 2 mons 3 days 04:05:06.5",
            ),
            (fields(0, -1, 0), "-1 days"),
            (fields(0, 0, 900_000_000), "00:15:00"),
            (fields(0, 0, 0), "00:00:00"),
            (fields(-14, 0, 0), "-1 years -2 mons"),
            (
                fields(1, 1, -360_000_000_001),
                "1 mon 1 day -100:00:00.000001",
            ),
            (fields(24, 2, 1), "2 years 2 days 00:00:00.000001"),
        ] {
            assert_eq!(interval.to_string(), text);
        }
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn test_from_str_reads_what_display_prints() {
        for interval in [
            fields(14, 3, 14_706_500_000),
            fields(0, -1, 0),
            fields(0, 0, 0),
            fields(-14, 0, 0),
            fields(1, 1, -360_000_000_001),
            fields(i32::MAX, i32::MIN, i64::MIN + 1),
        ] {
            assert_eq!(
                interval.to_string().parse::<IntervalFields>().unwrap(),
                interval
            );
        }
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn test_from_str_reads_what_postgres_reads() {
        for (text, interval) in [
            ("P1Y1WT2H", fields(12, 7, 7_200_000_000)),
            ("@ 1 hour ago", fields(0, 0, -3_600_000_000)),
            (" 1 day 2", fields(0, 1, 2_000_000)),
            ("1 week", fields(0, 7, 0)),
            ("1 days 1:2:03", fields(0, 1, 3_723_000_000)),
            ("00:00:00.1234567", fields(0, 0, 123_457)),
            ("1:00", fields(0, 0, 3_600_000_000)),
        ] {
            assert_eq!(
                text.parse::<IntervalFields>().unwrap(),
                interval,
                "{text:?}"
            );
        }
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn test_from_str_refuses_what_postgres_refuses() {
        for text in [
            "",
            "1 day 1 day",
            "00:60:00",
            "99999999999 years",
            "+-1:00:00",
            "-P1D",
            "p1d",
            "P1X",
        ] {
            assert!(text.parse::<IntervalFields>().is_err(), "{text:?}");
        }
    }
}
