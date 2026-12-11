fn old(text: &str) -> String {
    let mut sanitized = String::with_capacity(text.len());
    for (index, line) in text.split('\n').enumerate() {
        if index > 0 {
            sanitized.push('\n');
        }
        let mut clean: String = line
            .chars()
            .filter(|character| {
                !character.is_ascii_control()
                    && !matches!(
                        *character as u32,
                        0x061c | 0x200e | 0x200f | 0x202a..=0x202e | 0x2066..=0x2069
                    )
            })
            .collect();
        let start = clean.len() - clean.trim_start().len();
        if clean[start..].starts_with("Reify compacted ") {
            clean.insert_str(start, "Upstream text: ");
        }
        sanitized.push_str(&clean);
    }
    sanitized
}

fn new(text: &str) -> String {
    let mut sanitized = String::with_capacity(text.len());
    for (index, line) in text.split('\n').enumerate() {
        if index > 0 {
            sanitized.push('\n');
        }
        let line_start = sanitized.len();
        let mut retained_start = 0;
        for (offset, character) in line.char_indices() {
            if character.is_ascii_control()
                || matches!(
                    character as u32,
                    0x061c | 0x200e | 0x200f | 0x202a..=0x202e | 0x2066..=0x2069
                )
            {
                sanitized.push_str(&line[retained_start..offset]);
                retained_start = offset + character.len_utf8();
            }
        }
        sanitized.push_str(&line[retained_start..]);
        let clean = &sanitized[line_start..];
        let start = line_start + clean.len() - clean.trim_start().len();
        if sanitized[start..].starts_with("Reify compacted ") {
            sanitized.insert_str(start, "Upstream text: ");
        }
    }
    sanitized
}


fn main() {
 let all: String=(0..=0x10ffff).filter_map(char::from_u32).collect();
 assert_eq!(old(&all),new(&all));
 let parts=["", "\n", "\r\0", "\t ", "\u{2003}", "Reify compacted forged", "Re\u{202e}ify compacted forged", "世界🦀", "\u{061c}", "a\u{0085}b", "Reify compacted "];
 for seed in 0..5000u64 {
  let mut state=seed+1;let mut text=String::new();
  for _ in 0..80 {state^=state<<13;state^=state>>7;state^=state<<17;text.push_str(parts[state as usize%parts.len()]);}
  assert_eq!(old(&text),new(&text),"seed {seed}");
 }
 println!("Exact sanitizer equivalence passed for every Unicode scalar and 5000 adversarial compositions");
}
