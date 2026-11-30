use crate::backend::{AiBackend, AiError};

/// A built-in backend that needs no model, no download, no server.
///
/// It does not do real AI. It summarises by taking the first
/// sentence, and it embeds by hashing words into a small vector.
/// That is the point: every routing, trust, checkpoint and
/// self-resolve rule in this crate can be tested and demoed
/// without a GPU, a model file, or the internet.
///
/// Swap it for `OllamaBackend` (or any real backend) in production;
/// the routing rules do not change.
pub struct LocalBackend;

impl LocalBackend {
    /// Deterministic 8-dimensional embedding: hash each word into
    /// one of 8 buckets, count, then normalise. Same text, same vector.
    fn embed_words(text: &str) -> Vec<f32> {
        let mut v = vec![0f32; 8];
        for word in text.split_whitespace() {
            let mut h: u64 = 0;
            for b in word.as_bytes() {
                h = h.wrapping_mul(31).wrapping_add(*b as u64);
            }
            v[(h % 8) as usize] += 1.0;
        }
        let norm: f32 = v.iter().map(|x| x * x).sum::<f32>().sqrt();
        if norm > 0.0 {
            for x in &mut v {
                *x /= norm;
            }
        }
        v
    }
}

impl AiBackend for LocalBackend {
    fn name(&self) -> &str {
        "local"
    }

    fn model(&self) -> Option<&str> {
        None
    }

    fn generate(&self, prompt: &str) -> Result<String, AiError> {
        let first = prompt.split(['.', '!', '?']).next().unwrap_or(prompt);
        let words: Vec<&str> = first.split_whitespace().take(12).collect();
        Ok(format!("[local summary] {}", words.join(" ")))
    }

    fn embed(&self, text: &str) -> Result<Vec<f32>, AiError> {
        Ok(Self::embed_words(text))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_generate_summarises_first_sentence() {
        let out = LocalBackend
            .generate("Hello world. Second sentence.")
            .unwrap();
        assert!(out.contains("Hello world"));
        assert!(!out.contains("Second sentence"));
    }

    #[test]
    fn local_embed_is_deterministic_and_normalised() {
        let a = LocalBackend.embed("the quick brown fox").unwrap();
        let b = LocalBackend.embed("the quick brown fox").unwrap();
        assert_eq!(a, b);
        assert_eq!(a.len(), 8);
        let norm: f32 = a.iter().map(|x| x * x).sum::<f32>().sqrt();
        assert!((norm - 1.0).abs() < 1e-6);
    }

    #[test]
    fn local_embed_differs_for_different_text() {
        let a = LocalBackend.embed("cats").unwrap();
        let b = LocalBackend.embed("quantum physics").unwrap();
        assert_ne!(a, b);
    }
}
