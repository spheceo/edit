//! Half-open intervals shared by the timeline, downloads and transcript coverage.
//! Callers set the gap and boundary rules for their units.
/// Narrow a search only when both bounds are monotone. Callers apply
/// the same exact predicate to the candidates and to an unordered input.
pub(crate) fn candidates<T>(
    items: &[T],
    ordered: bool,
    before: impl Fn(&T) -> bool,
    through: impl Fn(&T) -> bool,
) -> &[T] {
    if !ordered {
        return items;
    }
    let first = items.partition_point(before);
    let stop = items.partition_point(through);
    items.get(first..stop).unwrap_or_default()
}

/// Coalesce sorted byte, frame or time intervals in place. Each caller
/// decides whether the next start is close enough to the current end.
pub(crate) fn join_sorted<T: Copy>(
    mut spans: Vec<(T, T)>,
    max: impl Fn(T, T) -> T,
    joins: impl Fn(T, T) -> bool,
) -> Vec<(T, T)> {
    spans.dedup_by(|next, current| {
        if !joins(current.1, next.0) {
            return false;
        }
        current.1 = max(current.1, next.1);
        true
    });
    spans
}

/// Spans joined where they touch or sit within `gap` frames.
pub fn frames(mut spans: Vec<(i64, i64)>, gap: i64) -> Vec<(i64, i64)> {
    spans.sort_unstable();
    join_sorted(spans, i64::max, |end, start| {
        start <= end.saturating_add(gap)
    })
}

/// Coverage of a transcript or a request, in source order.
pub(crate) fn heard(mut spans: Vec<[f64; 2]>, gap: f64) -> Vec<[f64; 2]> {
    spans.sort_by(|[a, _], [b, _]| a.total_cmp(b));
    spans.dedup_by(|[start, end], [_, to]| {
        let joins = *start <= *to + gap;
        if joins {
            *to = to.max(*end);
        }
        joins
    });
    spans
}

/// Visit just the gaps inside one request. A sorted union has increasing
/// ends as well as starts, so finding the first possible overlap is logarithmic.
pub(crate) fn gaps<'a, T: Copy + PartialOrd + 'a>(
    held: &'a [impl Copy + Into<(T, T)>],
    mut at: T,
    to: T,
) -> impl Iterator<Item = (T, T)> + 'a {
    let first = held.partition_point(|&span| span.into().1 <= at);
    held.iter()
        .skip(first)
        .copied()
        .map(Into::into)
        .take_while(move |&(start, _)| start < to)
        .chain(std::iter::once((to, to)))
        .filter_map(move |(start, end)| {
            let gap = (at < start).then_some((at, start));
            if end > at {
                at = end;
            }
            gap
        })
}

/// Frames of [from, to) that the supplied intervals leave uncovered.
pub fn uncovered(from: i64, to: i64, over: Vec<(i64, i64)>) -> Vec<(i64, i64)> {
    gaps(&frames(over, 0), from, to).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gaps_clip_to_the_request_and_skip_touching_or_nested_spans() {
        let held = frames(vec![(8, 10), (9, 10), (1, 4), (2, 3), (4, 6), (12, 20)], 0);
        assert_eq!(held, [(1, 6), (8, 10), (12, 20)]);
        assert_eq!(
            gaps(&held, 0, 21).collect::<Vec<_>>(),
            [(0, 1), (6, 8), (10, 12), (20, 21)]
        );
        assert_eq!(gaps(&held, 6, 12).collect::<Vec<_>>(), [(6, 8), (10, 12)]);
        assert_eq!(gaps(&held, 3, 7).collect::<Vec<_>>(), [(6, 7)]);
        assert!(gaps(&held, 3, 6).next().is_none());
        assert!(gaps(&held, 11, 11).next().is_none());
        assert_eq!(uncovered(1, 2, vec![]), [(1, 2)]);
        assert_eq!(
            frames(vec![(0, i64::MAX - 1), (i64::MAX - 1, i64::MAX)], 2),
            [(0, i64::MAX)]
        );
    }
}
