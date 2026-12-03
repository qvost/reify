import { HttpClient as NativeHttpClient, PreparedSession as NativePreparedSession, type HttpResponse as NativeHttpResponse } from './native'

export {
  PreparedPlan, cacheKey, compileWorkflowJson, induceSchemaJson, normalizeTargetJson,
  renderRequestJson, synthesizeJson, compileWorkflowJsonAsync, induceSchemaJsonAsync,
  executeWorkflowJsonAsync, probeUrlJsonAsync, probeAndSynthesizeJsonAsync,
  renderRequestJsonAsync, synthesizeJsonAsync, parseDocumentMarkdown, parseDocumentLinks,
  parseDocumentContacts, lookupProfile, listProfiles,
  type HttpClientOptions, type HttpHeader,
} from './native'

/** Stable error category shared by native exceptions and Promise rejections. */
export declare class ReifyError extends Error {
  constructor(message: string, code?: string)
  code: string
  static [Symbol.hasInstance](value: unknown): boolean
}

/** Complete response with raw bytes and optional decoding helpers. */
export interface HttpResponse extends NativeHttpResponse {
  json(): unknown
  text(encoding?: BufferEncoding): string
}

/** Isolated HTTP pool. Input errors still throw before a Promise is returned. */
export declare class HttpClient extends NativeHttpClient {
  request(method: string, url: string, headersJson?: string | null, body?: Buffer | null): Promise<HttpResponse>
  [Symbol.dispose](): void
}

/** Prepared validator, bounded response cache and pooled native transport. */
export declare class PreparedSession extends NativePreparedSession {
  call(argumentsJson: string, headersJson?: string | null): Promise<HttpResponse>
  [Symbol.dispose](): void
}
