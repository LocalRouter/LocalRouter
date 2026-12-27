//! Candle-based BERT token classifier for LLMLingua-2 prompt compression.
//!
//! Loads a BertForTokenClassification model from SafeTensors and classifies
//! each token as keep (label 1) or drop (label 0).

use candle_core::{Device, Module, Tensor};
use candle_nn::{linear, Linear, VarBuilder};
use candle_transformers::models::bert::{BertModel, Config, HiddenAct, DTYPE};
use candle_transformers::models::xlm_roberta::{self, XLMRobertaModel};
use std::ops::Range;
use std::path::Path;
use tokenizers::Tokenizer;
use tracing::{debug, info};

/// Most tokens the models take at once, with the two that frame the text.
const MAX_SEQUENCE_TOKENS: usize = 512;

/// The models LLMLingua-2 is trained on. They share their weights' layout but
/// not how they number positions.
enum Encoder {
    Bert(BertModel),
    XlmRoberta(XLMRobertaModel),
}

/// BERT token classifier for LLMLingua-2
pub struct CompressorModel {
    encoder: Encoder,
    /// Ids of the tokens that start and end every sequence.
    frame: (u32, u32),
    classifier: Linear, // hidden_size → 2 (drop, keep)
    tokenizer: Tokenizer,
    device: Device,
}

impl CompressorModel {
    /// Load model from SafeTensors files
    pub fn new(model_path: &Path, tokenizer_path: &Path, model_size: &str) -> Result<Self, String> {
        info!("Loading LLMLingua-2 compression model ({})", model_size);

        let device = select_device();
        debug!("Device: {:?}", device);

        let model_file = model_path.join("model.safetensors");
        if !model_file.exists() {
            return Err(format!("Model file not found at {:?}", model_file));
        }

        debug!("Loading model weights from {:?}", model_file);
        let vb = unsafe {
            VarBuilder::from_mmaped_safetensors(&[model_file], DTYPE, &device)
                .map_err(|e| format!("Failed to load SafeTensors: {}", e))?
        };

        // Load encoder (weight prefix: "bert." for BERT, "roberta." for XLM-RoBERTa)
        let (encoder, hidden_size, (start_token, end_token)) = if model_size == "xlm-roberta" {
            let config = xlm_roberta_config();
            let model = XLMRobertaModel::new(&config, vb.pp("roberta"))
                .map_err(|e| format!("Failed to load XLM-RoBERTa model: {}", e))?;
            (
                Encoder::XlmRoberta(model),
                config.hidden_size,
                ("<s>", "</s>"),
            )
        } else {
            let config = bert_config();
            let model = BertModel::load(vb.pp("bert"), &config)
                .map_err(|e| format!("Failed to load BERT model: {}", e))?;
            (Encoder::Bert(model), config.hidden_size, ("[CLS]", "[SEP]"))
        };

        // Load token classification head: Linear(hidden_size, 2)
        let classifier = linear(hidden_size, 2, vb.pp("classifier"))
            .map_err(|e| format!("Failed to load classifier: {}", e))?;

        // Load tokenizer
        let tokenizer_file = tokenizer_path.join("tokenizer.json");
        if !tokenizer_file.exists() {
            return Err(format!("Tokenizer not found at {:?}", tokenizer_file));
        }
        let tokenizer = Tokenizer::from_file(&tokenizer_file)
            .map_err(|e| format!("Failed to load tokenizer: {}", e))?;

        let token_id = |token: &str| {
            tokenizer
                .token_to_id(token)
                .ok_or_else(|| format!("Tokenizer has no {} token", token))
        };
        let frame = (token_id(start_token)?, token_id(end_token)?);

        info!("LLMLingua-2 model loaded successfully");
        Ok(Self {
            encoder,
            frame,
            classifier,
            tokenizer,
            device,
        })
    }

    /// Compress text by keeping tokens with highest keep probability.
    ///
    /// `rate` is the fraction of tokens to keep (0.0-1.0). Lower = more compression.
    /// `protected_mask` optionally marks words that must be kept regardless of score.
    /// Returns (compressed_text, original_token_count, compressed_token_count, kept_word_indices, protected_indices).
    #[allow(clippy::type_complexity)]
    pub fn compress_text(
        &self,
        text: &str,
        rate: f32,
        protected_mask: Option<&[bool]>,
    ) -> Result<(String, usize, usize, Vec<usize>, Vec<usize>), String> {
        if text.trim().is_empty() {
            return Ok((text.to_string(), 0, 0, vec![], vec![]));
        }

        // Split into words while tracking byte positions for whitespace preservation
        let mut word_positions: Vec<(usize, usize)> = Vec::new(); // (start, end) byte offsets
        {
            let mut in_word = false;
            let mut word_start = 0;
            for (i, c) in text.char_indices() {
                if c.is_whitespace() {
                    if in_word {
                        word_positions.push((word_start, i));
                        in_word = false;
                    }
                } else if !in_word {
                    word_start = i;
                    in_word = true;
                }
            }
            if in_word {
                word_positions.push((word_start, text.len()));
            }
        }
        let words: Vec<&str> = word_positions.iter().map(|&(s, e)| &text[s..e]).collect();
        if words.is_empty() {
            return Ok((text.to_string(), 0, 0, vec![], vec![]));
        }

        let original_word_count = words.len();
        let keep_count = (original_word_count as f32 * rate).ceil().max(1.0) as usize;

        if keep_count >= original_word_count {
            let all_indices: Vec<usize> = (0..original_word_count).collect();
            let protected_indices = protected_mask
                .map(|mask| {
                    mask.iter()
                        .enumerate()
                        .take(original_word_count)
                        .filter(|(_, &p)| p)
                        .map(|(i, _)| i)
                        .collect()
                })
                .unwrap_or_default();
            return Ok((
                text.to_string(),
                original_word_count,
                original_word_count,
                all_indices,
                protected_indices,
            ));
        }

        // Tokenize each word separately to map subwords → words
        let word_ids: Vec<Vec<u32>> = words
            .iter()
            .map(|word| {
                self.tokenizer
                    .encode(*word, false)
                    .map(|encoding| encoding.get_ids().to_vec())
                    .map_err(|e| format!("Tokenization failed: {}", e))
            })
            .collect::<Result<_, String>>()?;
        let word_keep_probs =
            score_words(&word_ids, self.frame, |ids| self.keep_probabilities(ids))?;

        // Keep the top N by probability
        let mut keep_set: std::collections::HashSet<usize> =
            highest_scores(&word_keep_probs, keep_count)
                .into_iter()
                .collect();

        // Union with protected indices (force-keep regardless of score)
        let mut protected_indices: Vec<usize> = Vec::new();
        if let Some(mask) = protected_mask {
            for (idx, &is_protected) in mask.iter().enumerate().take(original_word_count) {
                if is_protected {
                    protected_indices.push(idx);
                    keep_set.insert(idx);
                }
            }
        }

        let mut keep_indices: Vec<usize> = keep_set.into_iter().collect();
        keep_indices.sort(); // Restore original order

        // Reconstruct compressed text preserving original whitespace
        let mut compressed_text = String::new();
        for (i, &idx) in keep_indices.iter().enumerate() {
            let (word_start, word_end) = word_positions[idx];
            if i == 0 {
                // First kept word: preserve leading whitespace only if it's the actual first word
                if idx == 0 {
                    compressed_text.push_str(&text[..word_end]);
                } else {
                    // Use the whitespace immediately preceding this word
                    let ws_start = word_positions[idx - 1].1;
                    compressed_text.push_str(&text[ws_start..word_end]);
                }
            } else {
                let prev_kept_idx = keep_indices[i - 1];
                // Consecutive words in original: preserve exact whitespace between them
                // Non-consecutive: use the whitespace immediately preceding this word
                let ws_start = word_positions[idx - 1].1;
                // But if the previous kept word is adjacent (prev_kept_idx == idx - 1),
                // ws_start already points to the right place. For non-adjacent kept words,
                // check if the gap between kept words contains newlines and preserve them.
                if prev_kept_idx + 1 == idx {
                    // Consecutive in original text - exact whitespace
                    compressed_text.push_str(&text[ws_start..word_end]);
                } else {
                    // Non-consecutive: check the span between previous kept word and this one
                    let gap_start = word_positions[prev_kept_idx].1;
                    let gap = &text[gap_start..word_start];
                    if gap.contains('\n') {
                        // Preserve the newline + indentation from the original preceding whitespace
                        compressed_text.push_str(&text[ws_start..word_end]);
                    } else {
                        // No newlines in the gap - use a single space
                        compressed_text.push(' ');
                        compressed_text.push_str(&text[word_start..word_end]);
                    }
                }
            }
        }

        debug!(
            "Compressed {} → {} words (rate={:.2}, {} protected)",
            original_word_count,
            keep_indices.len(),
            rate,
            protected_indices.len(),
        );

        Ok((
            compressed_text,
            original_word_count,
            keep_indices.len(),
            keep_indices,
            protected_indices,
        ))
    }

    /// Run the model on one framed sequence: the probability of each token to
    /// be worth keeping.
    fn keep_probabilities(&self, ids: &[u32]) -> Result<Vec<f32>, String> {
        let tensor = |values: &[u32], what: &str| {
            Tensor::new(values, &self.device)
                .and_then(|t| t.unsqueeze(0))
                .map_err(|e| format!("Failed to create {}: {}", what, e))
        };
        let input_ids = tensor(ids, "input tensor")?;
        let attention_mask = tensor(&vec![1u32; ids.len()], "attention mask")?;
        let token_type_ids = tensor(&vec![0u32; ids.len()], "token_type_ids")?;

        // Forward pass: [1, seq_len] → [1, seq_len, hidden_size]
        let hidden_states = match &self.encoder {
            Encoder::Bert(model) => {
                model.forward(&input_ids, &token_type_ids, Some(&attention_mask))
            }
            Encoder::XlmRoberta(model) => model.forward(
                &input_ids,
                &attention_mask,
                &token_type_ids,
                None,
                None,
                None,
            ),
        }
        .map_err(|e| format!("Forward pass failed: {}", e))?;

        // Apply classifier: [1, seq_len, hidden_size] → [seq_len, 2]
        let logits: Vec<Vec<f32>> = self
            .classifier
            .forward(&hidden_states)
            .map_err(|e| format!("Classifier forward pass failed: {}", e))?
            .squeeze(0)
            .map_err(|e| format!("Failed to squeeze: {}", e))?
            .to_vec2()
            .map_err(|e| format!("Failed to extract logits: {}", e))?;

        // Softmax for 2 classes: P(keep) = exp(keep) / (exp(keep) + exp(drop))
        Ok(logits
            .iter()
            .map(|logits| 1.0 / (1.0 + (logits[0] - logits[1]).exp()))
            .collect())
    }
}

/// Group words into runs that fit the model, given each word's token count.
/// A word that is too long for one run gets a run of its own.
fn token_windows(token_counts: &[usize], max_tokens: usize) -> Vec<Range<usize>> {
    let mut windows = Vec::new();
    let mut start = 0;
    let mut tokens = 0;
    for (idx, &count) in token_counts.iter().enumerate() {
        if idx > start && tokens + count > max_tokens {
            windows.push(start..idx);
            start = idx;
            tokens = 0;
        }
        tokens += count;
    }
    if start < token_counts.len() {
        windows.push(start..token_counts.len());
    }
    windows
}

/// Per-word keep probability: the mean over the word's tokens.
///
/// The text is scored in windows of [`MAX_SEQUENCE_TOKENS`]. `score` takes a
/// sequence framed by the tokens in `frame` and returns one probability per
/// token.
fn score_words(
    word_ids: &[Vec<u32>],
    frame: (u32, u32),
    mut score: impl FnMut(&[u32]) -> Result<Vec<f32>, String>,
) -> Result<Vec<f32>, String> {
    let max_tokens = MAX_SEQUENCE_TOKENS - 2;
    let token_counts: Vec<usize> = word_ids.iter().map(Vec::len).collect();

    let mut scores = Vec::with_capacity(word_ids.len());
    for window in token_windows(&token_counts, max_tokens) {
        let words = &word_ids[window];
        let mut ids = vec![frame.0];
        ids.extend(words.iter().flatten().take(max_tokens));
        ids.push(frame.1);
        let token_scores = score(&ids)?;

        let mut tokens = token_scores[1..ids.len() - 1].iter();
        for word in words {
            let count = word.len().min(tokens.len());
            let sum: f32 = tokens.by_ref().take(count).sum();
            scores.push(if count > 0 { sum / count as f32 } else { 0.0 });
        }
    }
    Ok(scores)
}

/// The indices of the `count` highest scores.
fn highest_scores(scores: &[f32], count: usize) -> Vec<usize> {
    let mut ranked: Vec<usize> = (0..scores.len()).collect();
    ranked.sort_by(|&a, &b| {
        scores[b]
            .partial_cmp(&scores[a])
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    ranked.truncate(count);
    ranked
}

/// XLM-RoBERTa Large
fn xlm_roberta_config() -> xlm_roberta::Config {
    xlm_roberta::Config {
        vocab_size: 250102,
        hidden_size: 1024,
        num_hidden_layers: 24,
        num_attention_heads: 16,
        intermediate_size: 4096,
        hidden_act: candle_nn::Activation::Gelu,
        hidden_dropout_prob: 0.1,
        attention_probs_dropout_prob: 0.1,
        max_position_embeddings: 514,
        type_vocab_size: 1,
        layer_norm_eps: 1e-5,
        pad_token_id: 1,
        position_embedding_type: "absolute".to_string(),
    }
}

/// BERT Base Multilingual Cased
fn bert_config() -> Config {
    Config {
        vocab_size: 119647,
        hidden_size: 768,
        num_hidden_layers: 12,
        num_attention_heads: 12,
        intermediate_size: 3072,
        hidden_act: HiddenAct::Gelu,
        hidden_dropout_prob: 0.1,
        max_position_embeddings: 512,
        type_vocab_size: 2,
        initializer_range: 0.02,
        layer_norm_eps: 1e-12,
        pad_token_id: 0,
        position_embedding_type: candle_transformers::models::bert::PositionEmbeddingType::Absolute,
        use_cache: false,
        classifier_dropout: None,
        model_type: None,
    }
}

/// Select the best available compute device.
fn select_device() -> Device {
    #[cfg(target_os = "macos")]
    {
        match Device::new_metal(0) {
            Ok(device) => {
                info!("Using Metal GPU acceleration for compression");
                return device;
            }
            Err(e) => {
                info!("Metal not available: {}, using CPU", e);
            }
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        if candle_core::utils::cuda_is_available() {
            if let Ok(device) = Device::new_cuda(0) {
                info!("Using CUDA GPU acceleration for compression");
                return device;
            }
        }
    }
    Device::Cpu
}

// SAFETY: CompressorModel contains candle types (BertModel, Device) that hold
// Metal/CUDA resources without implementing Send/Sync. These are safe to move
// across threads, but concurrent access to the GPU command buffer is NOT safe.
// Callers MUST serialize access via a Mutex (see CompressionService).
unsafe impl Send for CompressorModel {}
unsafe impl Sync for CompressorModel {}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME: (u32, u32) = (101, 102);

    #[test]
    fn windows_hold_whole_words_up_to_the_limit() {
        assert_eq!(token_windows(&[3, 3, 3, 3], 6), [0..2, 2..4]);
        assert_eq!(token_windows(&[3, 3, 3], 8), [0..2, 2..3]);
        assert_eq!(token_windows(&[1, 9, 1], 6), [0..1, 1..2, 2..3]);
        assert_eq!(token_windows(&[0, 0, 9], 6), [0..2, 2..3]);
        assert!(token_windows(&[], 6).is_empty());
    }

    #[test]
    fn words_of_a_long_text_are_scored_from_start_to_end() {
        // Two tokens per word; the even words are worth keeping.
        let word_ids: Vec<Vec<u32>> = (0..2000).map(|i| vec![1000 + i, 5000 + i]).collect();
        let mut sequences = 0;
        let scores = score_words(&word_ids, FRAME, |ids| {
            sequences += 1;
            assert!(ids.len() <= MAX_SEQUENCE_TOKENS);
            assert_eq!((ids[0], *ids.last().unwrap()), FRAME);
            Ok(ids
                .iter()
                .map(|id| if id % 2 == 0 { 0.9 } else { 0.1 })
                .collect())
        })
        .unwrap();
        assert_eq!(sequences, 8); // 255 words fit one sequence
        assert_eq!(scores.len(), 2000);

        let mut kept = highest_scores(&scores, 1000);
        kept.sort();
        assert_eq!(kept, (0..2000).step_by(2).collect::<Vec<_>>());
    }

    #[test]
    fn a_word_longer_than_a_sequence_keeps_its_neighbours_scores() {
        let word_ids = vec![vec![2], vec![3; 2000], vec![], vec![4]];
        let scores = score_words(&word_ids, FRAME, |ids| {
            assert!(ids.len() <= MAX_SEQUENCE_TOKENS);
            Ok(ids.iter().map(|&id| id as f32 / 10.0).collect())
        })
        .unwrap();
        assert_eq!(scores[0], 0.2);
        assert!((scores[1] - 0.3).abs() < 1e-4);
        assert_eq!(scores[2], 0.0);
        assert_eq!(scores[3], 0.4);
    }
}
