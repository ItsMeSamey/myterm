//! The placement vector is bounded and sorted by (layer, z, id).
//! Record membership during the existing gather pass, then obtain ranges
//! without rescanning the vector for every paint layer.
pub(crate) const MAX_PLACEMENTS: usize = 4096;
const _: () = assert!(MAX_PLACEMENTS <= u16::MAX as usize);

#[derive(Default)]
pub(crate) struct LayerCounts([u16; 3]);

// Four compact endpoints partition the recognized prefix of the sorted
// vector. Unknown u32 layers sort after all known layers and are never painted.
#[derive(Clone, Copy, Default)]
pub(crate) struct LayerOffsets([u16; 4]);

impl LayerCounts {
    // The caller checks the full vector length against MAX_PLACEMENTS before
    // recording each admitted item (including unknown layer values).
    pub(crate) fn record(&mut self, layer: u32) {
        if let Some(count) = self.0.get_mut(layer as usize) {
            debug_assert!((*count as usize) < MAX_PLACEMENTS);
            *count += 1;
        }
    }

    pub(crate) fn offsets(self) -> LayerOffsets {
        let [a, b, c] = self.0;
        debug_assert!((a as usize + b as usize + c as usize) <= MAX_PLACEMENTS);
        LayerOffsets([0, a, a + b, a + b + c])
    }
}

impl LayerOffsets {
    // visit_images_inner rejects unrecognized requested layers before
    // admitting a render, so this index is always 0..3.
    pub(crate) fn range(self, layer: usize) -> std::ops::Range<usize> {
        self.0[layer] as usize..self.0[layer + 1] as usize
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn compare(layers: &[u32]) {
        let mut counts = LayerCounts::default();
        let mut placements = Vec::new();
        for (i, &layer) in layers.iter().take(MAX_PLACEMENTS).enumerate() {
            counts.record(layer);
            placements.push((layer, (i % 5) as i32 - 2, i % 7, i));
        }
        // Same ordered layer/z/id key as Ghostty placement preparation.
        placements.sort_unstable_by_key(|p| (p.0, p.1, p.2));
        let offsets = counts.offsets();
        let mut old_filter_calls = 0;
        let mut admitted_new_visits = 0;
        for layer in 0..3 {
            let previous = placements.iter().filter(|p| {
                old_filter_calls += 1;
                p.0 == layer as u32
            }).copied().collect::<Vec<_>>();
            let new = &placements[offsets.range(layer)];
            admitted_new_visits += new.len();
            assert_eq!(new, previous.as_slice());
        }
        assert_eq!(old_filter_calls, 3 * placements.len());
        assert_eq!(admitted_new_visits, placements.iter().filter(|p| p.0 < 3).count());
    }

    #[test]
    fn all_short_mixed_permutations_match_previous_filter() {
        let choices = [0, 1, 2, 3, u32::MAX];
        // Exhaustive sequences of all lengths 0..=5, including empty,
        // duplicate sort keys, and unrecognized layer values.
        for len in 0..=5 {
            for mut code in 0..5usize.pow(len) {
                let mut seq = Vec::with_capacity(len as usize);
                for _ in 0..len {
                    seq.push(choices[code % choices.len()]);
                    code /= choices.len();
                }
                compare(&seq);
            }
        }
    }

    #[test]
    fn maximum_and_truncated_vectors_never_overflow_and_match_previous() {
        compare(&vec![0; MAX_PLACEMENTS]);
        compare(&vec![1; MAX_PLACEMENTS]);
        compare(&vec![2; MAX_PLACEMENTS]);
        compare(&vec![u32::MAX; MAX_PLACEMENTS]);
        // Extra item is not admitted, equivalent to incomplete iterator cap.
        compare(&(0..=MAX_PLACEMENTS).map(|i| (i % 5) as u32).collect::<Vec<_>>());
        assert_eq!(std::mem::size_of::<LayerOffsets>(), 8);
        assert_eq!(LayerOffsets::default().range(0), 0..0);
        assert_eq!(LayerOffsets::default().range(1), 0..0);
        assert_eq!(LayerOffsets::default().range(2), 0..0);
    }
}
