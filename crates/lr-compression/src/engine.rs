//! Compression service managing the LLMLingua-2 Candle model lifecycle.

use crate::downloader::{self, repo_id_for_model};
use crate::model::CompressorModel;
use crate::protection;
use crate::types::*;
use lr_config::types::PromptCompressionConfig;
use lr_utils::paths;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::Mutex;
use tracing::info;

/// Compression service managing model lifecycle.
///
/// Uses a `Mutex` (not `RwLock`) because Metal/CUDA forward passes require
/// exclusive access to the GPU command buffer — concurrent "read" operations
/// would race on the underlying device.
pub struct CompressionService {
    config: PromptCompressionConfig,
    model: Arc<Mutex<Option<CompressorModel>>>,
    model_path: PathBuf,
    tokenizer_path: PathBuf,
}

impl CompressionService {
    /// Create a new compression service
    pub fn new(config: PromptCompressionConfig) -> Result<Self, String> {
        let config_dir =
            paths::config_dir().map_err(|e| format!("Failed to get config dir: {}", e))?;
        let compression_dir = config_dir.join("compression").join(&config.model_size);
        let model_path = compression_dir.join("model");
        let tokenizer_path = compression_dir.join("tokenizer");

        Ok(Self {
            config,
            model: Arc::new(Mutex::new(None)),
            model_path,
            tokenizer_path,
        })
    }

    /// Get current status
    pub async fn get_status(&self) -> CompressionStatus {
        let downloaded = downloader::is_downloaded(
            &self.model_path,
            &self.tokenizer_path,
            &self.config.model_size,
        );
        let loaded = self.model.lock().await.is_some();

        let model_size_bytes = if downloaded {
            std::fs::metadata(self.model_path.join("model.safetensors"))
                .ok()
                .map(|m| m.len())
        } else {
            None
        };

        CompressionStatus {
            model_downloaded: downloaded,
            model_loaded: loaded,
            model_size_bytes,
            model_repo: repo_id_for_model(&self.config.model_size).to_string(),
        }
    }

    /// Download the model from HuggingFace
    pub async fn download(&self, events: Option<lr_events::SharedEventSink>) -> Result<(), String> {
        downloader::download_model(
            &self.model_path,
            &self.tokenizer_path,
            &self.config.model_size,
            events,
        )
        .await
    }

    /// Load the model into memory (blocking — call from spawn_blocking)
    pub async fn load(&self) -> Result<(), String> {
        let mut guard = self.model.lock().await;
        if guard.is_some() {
            return Ok(());
        }

        if !downloader::is_downloaded(
            &self.model_path,
            &self.tokenizer_path,
            &self.config.model_size,
        ) {
            return Err("Model not downloaded. Download it first.".to_string());
        }

        let model_path = self.model_path.clone();
        let tokenizer_path = self.tokenizer_path.clone();
        let model_size = self.config.model_size.clone();

        let loaded = tokio::task::spawn_blocking(move || {
            // Files from two revisions, or damaged since, must not be loaded.
            downloader::verify_for_load(&model_path, &tokenizer_path, &model_size)?;
            CompressorModel::new(&model_path, &tokenizer_path, &model_size)
        })
        .await
        .map_err(|e| format!("Task join error: {}", e))??;

        *guard = Some(loaded);
        info!("Compression model loaded into memory");
        Ok(())
    }

    /// Unload model from memory
    pub async fn unload(&self) {
        *self.model.lock().await = None;
        info!("Compression model unloaded");
    }

    /// Run `work` with the model, loading it first if needed.
    ///
    /// Scoring a long text takes one model run per 512 tokens, so it is done
    /// on a thread where blocking is fine.
    async fn with_model<T: Send + 'static>(
        &self,
        work: impl FnOnce(&CompressorModel) -> Result<T, String> + Send + 'static,
    ) -> Result<T, String> {
        self.load().await?;
        let guard = self.model.clone().lock_owned().await;
        tokio::task::spawn_blocking(move || work(guard.as_ref().ok_or("Model not loaded")?))
            .await
            .map_err(|e| format!("Task join error: {}", e))?
    }

    /// Compress a single text string (for try-it-out)
    pub async fn compress_text(
        &self,
        text: &str,
        rate: f32,
        preserve_quoted: bool,
    ) -> Result<(String, usize, usize, Vec<usize>, Vec<usize>), String> {
        let text = text.to_string();
        self.with_model(move |model| {
            let protected_mask = protected_words(&text, preserve_quoted);
            model.compress_text(&text, rate, protected_mask.as_deref())
        })
        .await
    }

    /// Compress independent texts, holding the model once for the batch.
    ///
    /// Texts with fewer than `min_words` words are left unchanged (`None`).
    /// With `compression_notice`, each compressed text is prefixed with
    /// `[abridged] `, as chat messages are.
    pub async fn compress_texts(
        &self,
        texts: &[String],
        rate: f32,
        min_words: u32,
        preserve_quoted: bool,
        compression_notice: bool,
    ) -> Result<TextsCompression, String> {
        let start = Instant::now();
        let word_counts: Vec<usize> = texts
            .iter()
            .map(|text| text.split_whitespace().count())
            .collect();
        let selected: Vec<Option<String>> = texts
            .iter()
            .zip(&word_counts)
            .map(|(text, &words)| (words >= min_words as usize).then(|| text.clone()))
            .collect();

        // Without anything to compress the model is not needed.
        let compressed: Vec<Option<(String, usize)>> = if selected.iter().all(Option::is_none) {
            vec![None; texts.len()]
        } else {
            self.with_model(move |model| {
                selected
                    .into_iter()
                    .map(|text| {
                        let Some(text) = text else { return Ok(None) };
                        let protected_mask = protected_words(&text, preserve_quoted);
                        let (compressed, _orig, words, _kept, _protected) =
                            model.compress_text(&text, rate, protected_mask.as_deref())?;
                        Ok(Some(if compression_notice {
                            (format!("[abridged] {}", compressed), words + 1)
                        } else {
                            (compressed, words)
                        }))
                    })
                    .collect()
            })
            .await?
        };

        let compressed_tokens = compressed
            .iter()
            .zip(&word_counts)
            .map(|(text, &original)| text.as_ref().map_or(original, |(_, words)| *words))
            .sum();
        Ok(TextsCompression {
            outputs: compressed
                .into_iter()
                .map(|text| text.map(|(text, _)| text))
                .collect(),
            original_tokens: word_counts.iter().sum(),
            compressed_tokens,
            duration_ms: start.elapsed().as_millis() as u64,
        })
    }

    /// Compress chat messages for the pipeline.
    ///
    /// The last `preserve_recent` messages, tool messages and, unless
    /// `compress_system` is set, system messages are left unchanged.
    #[allow(clippy::too_many_arguments)]
    pub async fn compress_messages(
        &self,
        messages: &[CompressedMessage],
        rate: f32,
        preserve_recent: u32,
        compress_system: bool,
        min_message_words: u32,
        preserve_quoted: bool,
        compression_notice: bool,
    ) -> Result<CompressionResult, String> {
        let recent_start = messages.len().saturating_sub(preserve_recent as usize);
        let (compressible, texts): (Vec<usize>, Vec<String>) = messages[..recent_start]
            .iter()
            .enumerate()
            .filter(|(_, msg)| match msg.role.as_str() {
                "tool" | "function" => false,
                "system" | "developer" => compress_system,
                _ => true,
            })
            .map(|(idx, msg)| (idx, msg.content.clone()))
            .unzip();

        let result = self
            .compress_texts(
                &texts,
                rate,
                min_message_words,
                preserve_quoted,
                compression_notice,
            )
            .await?;

        let mut compressed_messages = messages.to_vec();
        for (idx, output) in compressible.into_iter().zip(result.outputs) {
            if let Some(content) = output {
                compressed_messages[idx].content = content;
            }
        }

        let original_tokens: usize = messages
            .iter()
            .map(|msg| msg.content.split_whitespace().count())
            .sum();
        let compressed_tokens = original_tokens - result.original_tokens + result.compressed_tokens;
        let ratio = if compressed_tokens > 0 {
            original_tokens as f32 / compressed_tokens as f32
        } else {
            1.0
        };

        Ok(CompressionResult {
            compressed_messages,
            original_count: messages.len(),
            original_tokens,
            compressed_tokens,
            ratio,
            duration_ms: result.duration_ms,
        })
    }

    /// Get the config
    pub fn config(&self) -> &PromptCompressionConfig {
        &self.config
    }
}

/// Which words of `text` must be kept, if quoted text is to be preserved.
fn protected_words(text: &str, preserve_quoted: bool) -> Option<Vec<bool>> {
    preserve_quoted.then(|| {
        let words: Vec<&str> = text.split_whitespace().collect();
        protection::detect_protected_words(&words)
    })
}

// SAFETY: CompressionService's internal model Mutex serializes all GPU access.
// The remaining fields (config, paths) are inherently Send+Sync.
unsafe impl Send for CompressionService {}
unsafe impl Sync for CompressionService {}

#[cfg(test)]
mod tests {
    use super::*;

    /// A service whose model is not there: whatever needs it fails.
    fn service_without_model() -> CompressionService {
        let nowhere = std::env::temp_dir().join("localrouter-no-compression-model");
        CompressionService {
            config: PromptCompressionConfig::default(),
            model: Arc::new(Mutex::new(None)),
            model_path: nowhere.join("model"),
            tokenizer_path: nowhere.join("tokenizer"),
        }
    }

    fn messages(roles: &[&str]) -> Vec<CompressedMessage> {
        roles
            .iter()
            .map(|role| CompressedMessage {
                role: role.to_string(),
                content: format!("{role} {}", "word ".repeat(50)),
            })
            .collect()
    }

    /// Fails if any message was selected for compression.
    async fn compress(roles: &[&str], preserve_recent: u32) -> Result<CompressionResult, String> {
        service_without_model()
            .compress_messages(
                &messages(roles),
                0.5,
                preserve_recent,
                false,
                10,
                false,
                true,
            )
            .await
    }

    #[tokio::test]
    async fn preserve_recent_covers_short_conversations() {
        for (count, preserve_recent) in [(6, 10), (6, 6), (2, 4), (0, 4)] {
            let roles = vec!["user"; count];
            let result = compress(&roles, preserve_recent).await.unwrap();
            assert_eq!(result.original_count, count);
            for (before, after) in messages(&roles).iter().zip(&result.compressed_messages) {
                assert_eq!(before.content, after.content);
            }
            assert_eq!(result.original_tokens, count * 51);
            assert_eq!(result.compressed_tokens, count * 51);
        }
        // Older messages do need the model.
        assert!(compress(&["user"; 6], 4).await.is_err());
        assert!(compress(&["user"; 6], 0).await.is_err());
    }

    #[tokio::test]
    async fn system_and_tool_messages_are_left_alone() {
        let roles = ["system", "developer", "tool", "function", "user"];
        assert!(compress(&roles, 1).await.is_ok());
        assert!(compress(&roles, 0).await.is_err());
    }
}
