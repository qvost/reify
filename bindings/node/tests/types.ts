import { HttpClient, PreparedSession, ReifyError, type HttpResponse, cacheKey, compileWorkflowJson, executeWorkflowJsonAsync, induceSchemaJson, induceSchemaJsonAsync, normalizeTargetJson, probeAndSynthesizeJsonAsync, probeUrlJsonAsync, renderRequestJson, synthesizeJson } from '..'

const client = new HttpClient({ timeoutMs: 20_000, connectTimeoutMs: 5_000, maxResponseBytes: 1024 })
const pending: Promise<HttpResponse> = client.request('POST', 'http://127.0.0.1:8080', '[]', Buffer.from('payload'))
const closed: boolean = client.closed
const key: string = cacheKey('https://example.com', 'search')
const target: string = normalizeTargetJson('https://example.com')
const schema: string = induceSchemaJson('[1,2]')
const output: string = synthesizeJson('https://example.com', '[]', null, null)
const workflow: string = compileWorkflowJson('{}', '[]')
const rendered: string = renderRequestJson('{}', '{}')
void [pending, closed, key, target, schema, output, workflow, rendered]
client.close()
client[Symbol.dispose]()
const asyncSchema: Promise<string> = induceSchemaJsonAsync('[1,2]')
const executed: Promise<string> = executeWorkflowJsonAsync(workflow, '{}', null, 2_000)
const probed: Promise<string> = probeUrlJsonAsync('https://example.com', null, 2_000)
const discovered: Promise<string> = probeAndSynthesizeJsonAsync('https://example.com')
const typedError: Error = new ReifyError('test', 'REIFY_SCHEMA')
void [asyncSchema, executed, probed, discovered, typedError]
async function decode(response: HttpResponse) {
  const value: unknown = response.json()
  const text: string = response.text('utf8')
  return { value, text }
}
void decode

// @ts-expect-error transport bodies must be explicit bytes
client.request('POST', 'http://127.0.0.1', '[]', { arbitrary: 'object' })
// @ts-expect-error compiler boundaries are explicit JSON strings
induceSchemaJson([{ id: 1 }])
// @ts-expect-error constructor uses a named options object
new HttpClient(20_000)
new PreparedSession('{}', { timeoutMs: 20_000 })
