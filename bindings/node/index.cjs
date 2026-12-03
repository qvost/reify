'use strict'

const native = require('./reify.node')

class ReifyError extends Error {
  constructor(message, code = 'REIFY_EXECUTION') {
    super(message)
    this.name = 'ReifyError'
    this.code = code
  }

  // Native errors already carry stable, redacted codes. Recognize them without
  // changing the original throw timing, stack or Promise rejection.
  static [Symbol.hasInstance](error) {
    return error instanceof Error && typeof error.code === 'string' && /^REIFY_[A-Z_]+$/.test(error.code)
  }
}

function responseMethods(response) {
  Object.defineProperties(response, {
    json: { value() { return JSON.parse(this.body.toString('utf8')) } },
    text: { value(encoding = 'utf8') { return this.body.toString(encoding) } },
  })
  return response
}

for (const [Class, method] of [[native.HttpClient, 'request'], [native.PreparedSession, 'call']]) {
  const invoke = Class.prototype[method]
  Object.defineProperty(Class.prototype, method, {
    value(...args) { return invoke.apply(this, args).then(responseMethods) },
    configurable: true,
    writable: true,
  })
  Object.defineProperty(Class.prototype, Symbol.dispose, {
    value() { this.close() },
  })
}

// Explicit exports keep the same names available to native Node ESM imports.
exports.ReifyError = ReifyError
exports.HttpClient = native.HttpClient
exports.PreparedPlan = native.PreparedPlan
exports.PreparedSession = native.PreparedSession
exports.cacheKey = native.cacheKey
exports.normalizeTargetJson = native.normalizeTargetJson
exports.induceSchemaJson = native.induceSchemaJson
exports.synthesizeJson = native.synthesizeJson
exports.compileWorkflowJson = native.compileWorkflowJson
exports.renderRequestJson = native.renderRequestJson
exports.induceSchemaJsonAsync = native.induceSchemaJsonAsync
exports.synthesizeJsonAsync = native.synthesizeJsonAsync
exports.compileWorkflowJsonAsync = native.compileWorkflowJsonAsync
exports.executeWorkflowJsonAsync = native.executeWorkflowJsonAsync
exports.probeUrlJsonAsync = native.probeUrlJsonAsync
exports.probeAndSynthesizeJsonAsync = native.probeAndSynthesizeJsonAsync
exports.renderRequestJsonAsync = native.renderRequestJsonAsync
exports.parseDocumentMarkdown = native.parseDocumentMarkdown
exports.parseDocumentLinks = native.parseDocumentLinks
exports.parseDocumentContacts = native.parseDocumentContacts
exports.lookupProfile = native.lookupProfile
exports.listProfiles = native.listProfiles
