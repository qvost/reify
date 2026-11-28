import { HttpClient, PreparedSession, type HttpResponse, cacheKey, compileWorkflowJson, induceSchemaJson, normalizeTargetJson, renderRequestJson, synthesizeJson } from '..'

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

// @ts-expect-error transport bodies must be explicit bytes
client.request('POST', 'http://127.0.0.1', '[]', { arbitrary: 'object' })
// @ts-expect-error compiler boundaries are explicit JSON strings
induceSchemaJson([{ id: 1 }])
// @ts-expect-error constructor uses a named options object
new HttpClient(20_000)
new PreparedSession('{}', { timeoutMs: 20_000 })
