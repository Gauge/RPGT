/// Writes a small valid GGUF header for tests. Tensor data is omitted, which
/// the reader never needs.
pub fn synthetic(
    architecture: &str,
    name: &str,
    tokens: &[&str],
    template: &str,
    shapes: &[&[u64]],
) -> Vec<u8> {
    fn string(out: &mut Vec<u8>, text: &str) {
        out.extend((text.len() as u64).to_le_bytes());
        out.extend(text.as_bytes());
    }
    fn text_key(out: &mut Vec<u8>, key: &str, value: &str) {
        string(out, key);
        out.extend(8u32.to_le_bytes());
        string(out, value);
    }
    let mut out = Vec::new();
    out.extend(b"GGUF");
    out.extend(3u32.to_le_bytes());
    out.extend((shapes.len() as u64).to_le_bytes());
    out.extend(7u64.to_le_bytes());
    text_key(&mut out, "general.architecture", architecture);
    text_key(&mut out, "general.name", name);
    string(&mut out, &format!("{architecture}.context_length"));
    out.extend(4u32.to_le_bytes());
    out.extend(32768u32.to_le_bytes());
    text_key(&mut out, "tokenizer.ggml.model", "gpt2");
    string(&mut out, "tokenizer.ggml.tokens");
    out.extend(9u32.to_le_bytes());
    out.extend(8u32.to_le_bytes());
    out.extend((tokens.len() as u64).to_le_bytes());
    for token in tokens {
        string(&mut out, token);
    }
    string(&mut out, "tokenizer.ggml.scores");
    out.extend(9u32.to_le_bytes());
    out.extend(6u32.to_le_bytes());
    out.extend((tokens.len() as u64).to_le_bytes());
    out.extend(std::iter::repeat_n(0u8, tokens.len() * 4));
    text_key(&mut out, "tokenizer.chat_template", template);
    for (index, shape) in shapes.iter().enumerate() {
        string(&mut out, &format!("blk.{index}.weight"));
        out.extend((shape.len() as u32).to_le_bytes());
        for dim in *shape {
            out.extend(dim.to_le_bytes());
        }
        out.extend(12u32.to_le_bytes());
        out.extend(0u64.to_le_bytes());
    }
    out
}
