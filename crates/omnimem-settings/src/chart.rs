//! Shapes for the panel's charts, worked out here so a template only places
//! them. Every chart is inline SVG or plain boxes sized by a percentage: no
//! script draws anything, so a chart is there when the page is, and each has
//! the same figures beside it as text or in a table.

use chrono::{Local, TimeZone};

/// `part` of `whole` as a percentage to one decimal place; nothing of
/// nothing is zero.
pub(crate) fn pct(part: u64, whole: u64) -> f64 {
    if whole == 0 {
        0.0
    } else {
        (part as f64 * 1000.0 / whole as f64).round() / 10.0
    }
}

/// One column of a column chart, in the chart's own units.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Column {
    pub(crate) x: f64,
    pub(crate) w: f64,
    pub(crate) y: f64,
    pub(crate) h: f64,
    /// Where the column starts, as a percentage of the width, for a label
    /// placed under it in HTML.
    pub(crate) left: f64,
}

/// Columns for `values` in a `width` by `height` box with `gap` between
/// them, and the value the tallest stands for (at least 1, so an empty
/// chart still has a scale). A value above zero is never drawn thinner
/// than one unit: a week with one session must not look like a week with
/// none.
pub(crate) fn columns(values: &[u64], width: f64, height: f64, gap: f64) -> (u64, Vec<Column>) {
    let peak = values.iter().copied().max().unwrap_or(0).max(1);
    let slot = width / values.len().max(1) as f64;
    let round = |n: f64| (n * 10.0).round() / 10.0;
    let shapes = values
        .iter()
        .enumerate()
        .map(|(i, value)| {
            let h = if *value == 0 {
                0.0
            } else {
                (*value as f64 / peak as f64 * height).max(1.0)
            };
            Column {
                x: round(i as f64 * slot + gap / 2.0),
                w: round(slot - gap),
                y: round(height - h),
                h: round(h),
                left: round(i as f64 * 100.0 / values.len().max(1) as f64),
            }
        })
        .collect();
    (peak, shapes)
}

/// A day as an axis label: `7 Jun`.
pub(crate) fn day_label(seconds: f64) -> String {
    Local
        .timestamp_opt(seconds as i64, 0)
        .single()
        .map(|t| t.format("%-d %b").to_string())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_share_is_a_percentage_to_one_decimal_and_nothing_of_nothing_is_zero() {
        assert_eq!(pct(1, 3), 33.3);
        assert_eq!(pct(2, 3), 66.7);
        assert_eq!(pct(5, 5), 100.0);
        assert_eq!(pct(0, 0), 0.0);
    }

    #[test]
    fn columns_fill_the_box_and_the_tallest_reaches_the_top() {
        let (peak, shapes) = columns(&[0, 5, 10, 1], 400.0, 100.0, 4.0);
        assert_eq!(peak, 10);
        assert_eq!(shapes.len(), 4);
        // Nothing is no column at all, and something is never invisible.
        assert_eq!((shapes[0].h, shapes[0].y), (0.0, 100.0));
        assert_eq!((shapes[1].h, shapes[1].y), (50.0, 50.0));
        assert_eq!((shapes[2].h, shapes[2].y), (100.0, 0.0));
        assert_eq!(shapes[3].h, 10.0);
        assert_eq!((shapes[0].x, shapes[0].w), (2.0, 96.0));
        assert_eq!(shapes[3].left, 75.0);
        let (_, tiny) = columns(&[1, 1000], 100.0, 50.0, 2.0);
        assert_eq!(tiny[0].h, 1.0);
    }

    #[test]
    fn an_empty_chart_still_has_a_scale() {
        let (peak, shapes) = columns(&[0, 0, 0], 300.0, 100.0, 4.0);
        assert_eq!(peak, 1);
        assert!(shapes.iter().all(|c| c.h == 0.0));
        assert_eq!(columns(&[], 300.0, 100.0, 4.0), (1, Vec::new()));
    }
}
