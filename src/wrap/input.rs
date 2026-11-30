pub fn drop_status_row_mouse(data: &[u8], first_status_row: u16) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut i = 0;
    while i < data.len() {
        if let Some(len) = sgr_mouse_on_row(&data[i..], first_status_row) {
            i += len;
            continue;
        }
        out.push(data[i]);
        i += 1;
    }
    out
}

fn sgr_mouse_on_row(data: &[u8], first_status_row: u16) -> Option<usize> {
    let body = data.strip_prefix(b"\x1b[<")?;
    let end = body.iter().position(|b| matches!(b, b'M' | b'm'))?;
    let fields = std::str::from_utf8(&body[..end]).ok()?;
    let mut numbers = fields.split(';').map(|n| n.parse::<u16>().ok());
    let (_, _, row) = (numbers.next()??, numbers.next()??, numbers.next()??);
    (row >= first_status_row && numbers.next().is_none()).then_some(3 + end + 1)
}

pub fn is_typing(data: &[u8]) -> bool {
    data.first() != Some(&0x1b) || data.starts_with(b"\x1b[200~")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_reports_are_not_typing_but_keys_and_pastes_are() {
        assert!(is_typing(b"a"));
        assert!(is_typing(b"\r"));
        assert!(is_typing(b"\x1b[200~draft\x1b[201~"));
        assert!(!is_typing(b"\x1b[I"));
        assert!(!is_typing(b"\x1b[O"));
        assert!(!is_typing(b"\x1b[12;40R"));
    }

    #[test]
    fn clicks_on_the_status_row_never_reach_the_child() {
        assert_eq!(drop_status_row_mouse(b"a\x1b[<0;10;24Mb\x1b[<0;10;23m", 23), b"ab");
        assert_eq!(drop_status_row_mouse(b"\x1b[<0;10;22M", 23), b"\x1b[<0;10;22M");
        assert_eq!(drop_status_row_mouse(b"\x1b[A", 23), b"\x1b[A");
    }
}
