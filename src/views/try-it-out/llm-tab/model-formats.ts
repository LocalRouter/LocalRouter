/**
 * What OpenAI's models accept of a request. A model id may carry the name of
 * its provider ("OpenAI/gpt-image-1").
 */

function isGptImageModel(modelId: string): boolean {
  return /gpt-image|chatgpt-image/i.test(modelId)
}

/** GPT image models always answer in base64 and refuse the parameter. */
export function imageResponseFormat(modelId: string): 'b64_json' | undefined {
  return isGptImageModel(modelId) ? undefined : 'b64_json'
}

/** Only Whisper models report the language and duration; OpenAI's others know plain JSON alone. */
export function transcriptionResponseFormat(modelId: string): 'json' | 'verbose_json' {
  return /gpt-.*transcribe/i.test(modelId) ? 'json' : 'verbose_json'
}

/** The sizes to offer for a model. */
export function getSizesForModel(modelId: string): string[] {
  const model = modelId.toLowerCase()
  if (isGptImageModel(model)) return ['1024x1024', '1536x1024', '1024x1536', 'auto']
  if (model.includes('dall-e-2')) return ['256x256', '512x512', '1024x1024']
  if (model.includes('dall-e-3')) return ['1024x1024', '1024x1792', '1792x1024']
  return ['512x512', '768x768', '1024x1024', '1024x768', '768x1024', '1536x1024', '1024x1536']
}
