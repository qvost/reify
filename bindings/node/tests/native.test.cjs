'use strict'
const assert = require('node:assert/strict')
const { readFileSync } = require('node:fs')
const http = require('node:http')
const { once } = require('node:events')
const { join } = require('node:path')
const { test } = require('node:test')
const { Worker } = require('node:worker_threads')
const { pathToFileURL } = require('node:url')
const { execFile } = require('node:child_process')
const { promisify } = require('node:util')
const packagePath = process.env.REIFY_NODE_PACKAGE || '..'
const reify = require(packagePath)

const captures = readFileSync(join(__dirname, '../../fixtures/captures.json'), 'utf8')
const errorCode = (code) => (error) => error instanceof Error && error.code === code

async function fixture(t) {
  const calls = []
  const timers = new Set()
  const server = http.createServer((req, res) => {
    calls.push({ path: req.url, port: req.socket.remotePort, headers: req.rawHeaders })
    const url = new URL(req.url, 'http://localhost')
    if (url.pathname === '/slow') {
      res.writeHead(200, { 'content-length': '1' })
      res.flushHeaders()
      const timer = setTimeout(() => { timers.delete(timer); res.end('x') }, 200)
      timers.add(timer)
    } else if (req.method === 'POST') {
      const chunks = []
      req.on('data', chunk => chunks.push(chunk))
      req.on('end', () => res.end(Buffer.concat(chunks)))
    } else if (url.pathname === '/truncated') {
      res.writeHead(200, { 'content-length': '100', connection: 'close' })
      res.end('short')
      res.on('finish', () => res.socket?.destroy())
    } else {
      const body = url.pathname === '/binary' ? Buffer.from([0, 255, 128, 104, 105])
        : url.pathname === '/items' ? JSON.stringify({ items: [{ id: 1, title: url.searchParams.get('q') }] }) : 'hello'
      res.writeHead(url.pathname === '/redirect' ? 302 : url.pathname === '/status' ? 503 : 200, {
        'content-length': Buffer.byteLength(body), 'set-cookie': ['a=1', 'b=2'], 'x-bytes': '\xff',
        ...(url.pathname === '/redirect' ? { location: '/must-not-follow' } : {}),
      })
      res.end(body)
    }
  })
  server.listen(0, '127.0.0.1')
  await once(server, 'listening')
  t.after(async () => {
    for (const timer of timers) clearTimeout(timer)
    server.closeAllConnections()
    await new Promise((resolve, reject) => server.close(err => err ? reject(err) : resolve()))
  })
  return { url: `http://127.0.0.1:${server.address().port}`, calls }
}

test('native addon exports core and schema APIs with exact integer induction', () => {
  assert.equal(typeof reify.HttpClient, 'function')
  assert.deepEqual(JSON.parse(reify.normalizeTargetJson('HTTPS://Example.COM/a///#x', ' Search\tRust ')), { url: 'https://example.com/a', goal: 'search rust' })
  assert.equal(reify.cacheKey('https://example.com/a', ' Search Rust '), reify.cacheKey('http://example.com/b', 'search rust'))
  assert.match(reify.cacheKey('https://example.com'), /^[0-9a-f]{64}$/)
  const schema = JSON.parse(reify.induceSchemaJson('[{"id":18446744073709551615},{"id":1,"extra":true}]'))
  assert.equal(schema.properties.id.type, 'integer')
  assert.deepEqual(schema.required, ['id'])
  assert.equal(reify.induceSchemaJson('[]'), '{}')
})

test('Node ESM imports expose the same named native functions', async () => {
  const esm = await import(pathToFileURL(require.resolve(packagePath)))
  assert.equal(esm.HttpClient, reify.HttpClient)
  assert.equal(esm.induceSchemaJson('[1,2]'), reify.induceSchemaJson('[1,2]'))
  assert.equal(esm.ReifyError, reify.ReifyError)
  assert.equal(esm.synthesizeJsonAsync, reify.synthesizeJsonAsync)
  assert.equal(esm.executeWorkflowJsonAsync, reify.executeWorkflowJsonAsync)
  assert.equal(esm.probeUrlJsonAsync, reify.probeUrlJsonAsync)
  assert.equal(esm.probeAndSynthesizeJsonAsync, reify.probeAndSynthesizeJsonAsync)
})

test('document and embedded catalog helpers use the native core', () => {
  const html = "<main><h1>Research</h1><a href='/about'>About</a><a href='mailto:research@example.com'>Contact</a></main>"
  assert.match(reify.parseDocumentMarkdown(html, 'https://example.com'), /Research/)
  assert.ok(JSON.parse(reify.parseDocumentLinks(html, 'https://example.com')).some(link => link.href === 'https://example.com/about'))
  assert.ok(JSON.parse(reify.parseDocumentContacts(html, 'https://example.com')).emails.includes('research@example.com'))
  assert.ok(JSON.parse(reify.listProfiles()).length > 0)
  assert.equal(JSON.parse(reify.lookupProfile('https://news.ycombinator.com')).name, 'Hacker News')
  assert.equal(JSON.parse(reify.lookupProfile('https://unmatched.example')), null)
})

test('async compiler helpers yield, preserve results and reject ReifyError instances', async () => {
  const samples = JSON.stringify(Array.from({ length: 1024 }, (_, i) => ({ id: i, title: `item-${i}` })))
  let ticked = false
  const tick = new Promise(resolve => setImmediate(() => { ticked = true; resolve() }))
  const pending = reify.induceSchemaJsonAsync(samples)
  assert.ok(pending instanceof Promise)
  await tick
  assert.ok(ticked)
  assert.deepEqual(JSON.parse(await pending), JSON.parse(reify.induceSchemaJson(samples)))
  const output = JSON.parse(await reify.synthesizeJsonAsync('http://127.0.0.1:1', captures))
  assert.equal(output.primary_tool_name, JSON.parse(reify.synthesizeJson('http://127.0.0.1:1', captures)).primary_tool_name)
  const tool = JSON.stringify(output.tools[0])
  assert.equal(await reify.renderRequestJsonAsync(tool, '{"q":"async"}'), reify.renderRequestJson(tool, '{"q":"async"}'))
  await assert.rejects(reify.induceSchemaJsonAsync('{}'), error => error instanceof reify.ReifyError && error.code === 'REIFY_JSON')
  assert.throws(() => reify.induceSchemaJson('{}'), error => error instanceof reify.ReifyError)
})

test('response decoding preserves bytes and Symbol.dispose closes clients and sessions', async t => {
  const { url } = await fixture(t)
  const output = JSON.parse(reify.synthesizeJson(url, captures.replaceAll('http://127.0.0.1:1', url)))
  const session = new reify.PreparedSession(JSON.stringify(output.tools[0]))
  const response = await session.call('{"q":"decoded"}')
  assert.equal(response.json().items[0].title, 'decoded')
  assert.equal(response.text(), response.body.toString())
  session[Symbol.dispose]()
  assert.equal(session.closed, true)
  const client = new reify.HttpClient()
  assert.equal((await client.request('GET', url)).text(), 'hello')
  client[Symbol.dispose]()
  assert.equal(client.closed, true)
})

test('capture to synthesis to rendering to real in-process HTTP', async t => {
  const { url } = await fixture(t)
  const frames = captures.replaceAll('http://127.0.0.1:1', url)
  const output = JSON.parse(reify.synthesizeJson(url, frames, 'search items'))
  const tool = output.tools[0]
  assert.equal(output.primary_tool_name, tool.definition.name)
  const request = JSON.parse(reify.renderRequestJson(JSON.stringify(tool), JSON.stringify({ q: 'café & tea' })))
  const client = new reify.HttpClient()
  try {
    const response = await client.request(request.method, request.url)
    assert.equal(response.status, 200)
    assert.equal(JSON.parse(response.body.toString('utf8')).items[0].title, 'café & tea')
  } finally { client.close() }
  assert.equal(client.closed, true)
})

test('prepared session reuses its compiled validator and pooled connection', async t => {
  const { url, calls } = await fixture(t)
  const frames = captures.replaceAll('http://127.0.0.1:1', url)
  const output = JSON.parse(reify.synthesizeJson(url, frames, 'search items'))
  const tool = output.tools[0]
  const session = new reify.PreparedSession(JSON.stringify(tool))
  try {
    assert.equal(session.closed, false)
    for (const q of ['prepared-one', 'prepared-two']) {
      const response = await session.call(JSON.stringify({ q }))
      assert.equal(response.status, 200)
      assert.equal(JSON.parse(response.body.toString('utf8')).items[0].title, q)
    }
  } finally { session.close() }
  assert.equal(session.closed, true)
  assert.equal(calls.length, 2)
  assert.equal(new Set(calls.map(call => call.port)).size, 1)
  assert.throws(() => session.call('{"q":"closed"}'), errorCode('REIFY_EXECUTION'))
})

test('compiled workflows execute typed sequential steps and refuse single-call rendering', async t => {
  const { url, calls } = await fixture(t)
  const output = JSON.parse(reify.synthesizeJson(url, captures.replaceAll('http://127.0.0.1:1', url)))
  const tool = output.primary_tool_name
  const recipe = { name: 'search_twice', description: 'Search and refine.', inputSchema: { type: 'object', properties: {} },
    steps: [{ id: 'first', tool, arguments: { q: 'rust' } },
      { id: 'second', tool, arguments: { q: null }, bindings: [{ target: '/q', source: { from: 'step', step: 'first', path: '$.items[0].title' } }] }],
    output: { from: 'step', step: 'second', path: '$.items' } }
  const compiled = reify.compileWorkflowJson(JSON.stringify(recipe), JSON.stringify(output.tools))
  assert.equal(JSON.parse(compiled).execution_mode, 'workflow')
  assert.throws(() => reify.renderRequestJson(compiled, '{}'), errorCode('REIFY_PROTOCOL'))
  const pending = reify.executeWorkflowJsonAsync(compiled, '{}')
  assert.ok(pending instanceof Promise)
  assert.deepEqual(JSON.parse(await pending), { result: [{ id: 1, title: 'rust' }], completedSteps: ['first', 'second'] })
  assert.deepEqual(calls.map(call => call.path), ['/items?q=rust', '/items?q=rust'])
  await assert.rejects(reify.executeWorkflowJsonAsync('{}', '{}'), errorCode('REIFY_JSON'))
  for (const timeout of [0, 20_001, -1, 1.5, NaN, Infinity]) {
    assert.throws(() => reify.executeWorkflowJsonAsync(compiled, '{}', null, timeout), errorCode('REIFY_PROTOCOL'))
  }
  assert.equal(calls.length, 2)
})

test('probe APIs reject private targets and oversized goals before dispatch', async t => {
  const { url, calls } = await fixture(t)
  for (const probe of [reify.probeUrlJsonAsync, reify.probeAndSynthesizeJsonAsync]) {
    await assert.rejects(probe(url), error => error instanceof reify.ReifyError
      && error.code === 'REIFY_INVALID_TARGET' && !error.message.includes(url))
    assert.throws(() => probe(url, 'x'.repeat(4_194_305)), errorCode('REIFY_CAPACITY'))
    await assert.rejects(probe(url, null, 0), errorCode('REIFY_PROTOCOL'))
  }
  assert.equal(calls.length, 0)
})

test('preserves binary, duplicate fields and exact paths, reuses connections and never follows redirects or retries statuses', async t => {
  const { url, calls } = await fixture(t)
  const client = new reify.HttpClient()
  try {
    await client.request('GET', `${url}/binary//?a=1&a=2`, '[["x-pair","one"],["x-pair","two"]]')
    const response = await client.request('GET', `${url}/binary`)
    assert.ok(Buffer.isBuffer(response.body))
    assert.deepEqual(response.body, Buffer.from([0, 255, 128, 104, 105]))
    assert.equal(response.protocol, 'HTTP/1.1')
    assert.deepEqual(response.headers.filter(h => h.name === 'set-cookie').map(h => h.value.toString()), ['a=1', 'b=2'])
    assert.deepEqual(response.headers.find(h => h.name === 'x-bytes').value, Buffer.from([255]))
    assert.equal((await client.request('GET', `${url}/redirect`)).status, 302)
    assert.equal((await client.request('GET', `${url}/status`)).status, 503)
    const body = Buffer.from([0, 255, 128, 101])
    const pending = client.request('POST', `${url}/echo`, '[["content-type","application/octet-stream"]]', body)
    body.fill(0) // Native admission copied the bytes before returning the Promise.
    assert.deepEqual((await pending).body, Buffer.from([0, 255, 128, 101]))
  } finally { client.close() }
  assert.equal(calls.length, 5)
  assert.equal(new Set(calls.map(c => c.port)).size, 1)
  assert.equal(calls[0].path, '/binary//?a=1&a=2')
  assert.ok(calls[0].headers.includes('one') && calls[0].headers.includes('two'))
})

test('body limits, truncated responses and whole-body deadline reject typed errors', async t => {
  const { url } = await fixture(t)
  const small = new reify.HttpClient({ maxResponseBytes: 4 })
  const fast = new reify.HttpClient({ timeoutMs: 50, connectTimeoutMs: 30 })
  const ordinary = new reify.HttpClient()
  try {
    await assert.rejects(small.request('GET', url), errorCode('REIFY_CAPACITY'))
    await assert.rejects(ordinary.request('GET', `${url}/truncated`), errorCode('REIFY_EXECUTION'))
    const start = performance.now()
    await assert.rejects(fast.request('GET', `${url}/slow`), errorCode('REIFY_EXECUTION'))
    assert.ok(performance.now() - start < 1000)
  } finally { small.close(); fast.close(); ordinary.close() }
})

test('preflight rejects malformed input, redacts diagnostics and releases idle ownership on close', async t => {
  const { url, calls } = await fixture(t)
  const client = new reify.HttpClient()
  try {
    for (const name of ['Host', 'Content-Length', 'Transfer-Encoding', 'Connection', 'Upgrade', 'Proxy-Authorization']) {
      assert.throws(() => client.request('GET', url, JSON.stringify([[name, 'SECRET']])), errorCode('REIFY_HEADERS'))
    }
    assert.throws(() => client.request('CONNECT', url), errorCode('REIFY_PROTOCOL'))
    assert.throws(() => reify.synthesizeJson(url, '[{"SECRET_INVALID":true}]'), e => errorCode('REIFY_JSON')(e) && !e.message.includes('SECRET'))
    assert.throws(() => reify.induceSchemaJson(' '.repeat(4_194_305)), errorCode('REIFY_CAPACITY'))
    assert.throws(() => reify.normalizeTargetJson('https://user:SECRET@example.com'), e => errorCode('REIFY_INVALID_TARGET')(e) && !e.message.includes('SECRET'))
    client.close(); client.close()
    assert.equal(client.closed, true)
    assert.throws(() => client.request('GET', url), errorCode('REIFY_EXECUTION'))
    assert.equal(calls.length, 0)
    for (const options of [{ timeoutMs: 0 }, { timeoutMs: 1 }, { maxResponseBytes: 4_194_305 },
      ...[-1, 1.5, NaN, Infinity, 4_294_967_297].map(maxResponseBytes => ({ maxResponseBytes }))]) {
      assert.throws(() => new reify.HttpClient(options), errorCode('REIFY_PROTOCOL'))
    }
  } finally { client.close() }
})

test('HTTP yields to the event loop and close preserves accepted work', async t => {
  const { url } = await fixture(t)
  const client = new reify.HttpClient()
  const accepted = client.request('GET', `${url}/slow`)
  client.close()
  assert.throws(() => client.request('GET', url), errorCode('REIFY_EXECUTION'))
  let ticked = false
  const tick = setTimeout(() => { ticked = true }, 20)
  try {
    assert.equal((await accepted).body.toString(), 'x')
    assert.ok(ticked)
  } finally { clearTimeout(tick); client.close() }
})

test('addon can be loaded and unloaded in independent Node worker environments', { timeout: 10_000 }, async t => {
  const { url } = await fixture(t)
  const modulePath = require.resolve(packagePath)
  const workers = Array.from({ length: 3 }, () => new Worker(`
    const { parentPort, workerData } = require('node:worker_threads')
    const { HttpClient, induceSchemaJson } = require(workerData.modulePath)
    const client = new HttpClient()
    client.request('GET', workerData.url).then(response => {
      client.close()
      parentPort.postMessage({ body: response.body.toString(), schema: induceSchemaJson('[1,2]') })
    }).catch(error => { throw error })
  `, { eval: true, workerData: { modulePath, url } }))
  t.after(async () => { await Promise.all(workers.map(worker => worker.terminate())) })
  const results = await Promise.all(workers.map(async worker => {
    // A worker can emit exit before the message promise resumes this function.
    const [[message], [code]] = await Promise.all([once(worker, 'message'), once(worker, 'exit')])
    assert.equal(code, 0)
    return message
  }))
  for (const result of results) assert.deepEqual(result, { body: 'hello', schema: '{"type":"integer"}' })
  // A worker environment shutting down must not invalidate the main environment.
  const client = new reify.HttpClient()
  try { assert.equal((await client.request('GET', url)).status, 200) } finally { client.close() }
})

test('a process with only worker addon environments can tear down and restart the native runtime', { timeout: 20_000 }, async () => {
  // This child deliberately never imports the addon on its main thread. Each
  // worker is the last registered Node-API environment when it exits.
  const script = `
    const assert = require('node:assert/strict')
    const http = require('node:http')
    const { once } = require('node:events')
    const { Worker } = require('node:worker_threads')
    async function run() {
      const server = http.createServer((req, res) => res.end('restart-ok'))
      server.listen(0, '127.0.0.1')
      await once(server, 'listening')
      const url = 'http://127.0.0.1:' + server.address().port
      try {
        for (let i = 0; i < 3; i++) {
          const worker = new Worker(\`
            const { parentPort, workerData } = require('node:worker_threads')
            const { HttpClient } = require(workerData.modulePath)
            const client = new HttpClient()
            client.request('GET', workerData.url).then(response => {
              client.close()
              parentPort.postMessage(response.body.toString())
            }).catch(error => { throw error })
          \`, { eval: true, workerData: { modulePath: process.argv[1], url } })
          const exited = once(worker, 'exit')
          const [message] = await once(worker, 'message')
          assert.equal(message, 'restart-ok')
          const [code] = await exited
          assert.equal(code, 0)
        }
      } finally {
        server.closeAllConnections()
        await new Promise(resolve => server.close(resolve))
      }
    }
    run().catch(error => { process.stderr.write(String(error)); process.exit(1) })
  `
  await promisify(execFile)(process.execPath, ['-e', script, require.resolve(packagePath)], { timeout: 15_000 })
})
