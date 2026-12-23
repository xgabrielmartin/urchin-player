pub fn last_offset(len: usize, height: usize) -> usize {
    len.saturating_sub(height.max(1))
}

pub fn to_show(row: usize, offset: usize, height: usize) -> usize {
    offset.clamp((row + 1).saturating_sub(height.max(1)), row)
}

pub fn by(lines: isize, offset: usize, len: usize, height: usize) -> usize {
    offset.saturating_add_signed(lines).min(last_offset(len, height))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_moves_only_as_far_as_it_must_to_show_a_row() {
        assert_eq!(to_show(5, 0, 10), 0, "already in view");
        assert_eq!(to_show(9, 0, 10), 0, "the last row in view");
        assert_eq!(to_show(10, 0, 10), 1);
        assert_eq!(to_show(30, 4, 10), 21);
        assert_eq!(to_show(3, 8, 10), 3, "above the view");
        assert_eq!(to_show(3, 8, 0), 3, "a list with no height yet");
    }

    #[test]
    fn scrolling_stops_at_both_ends() {
        assert_eq!(by(3, 0, 50, 10), 3);
        assert_eq!(by(-3, 1, 50, 10), 0);
        assert_eq!(by(3, 39, 50, 10), 40);
        assert_eq!(by(3, 0, 5, 10), 0, "everything fits");
        assert_eq!(by(isize::MIN, 40, 50, 10), 0);
        assert_eq!(by(isize::MAX, 1, 50, 10), 40);
    }
}
