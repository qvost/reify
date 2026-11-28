'use strict'

// The source scaffold builds one local Node-API addon. Publishing platform
// packages and automatic binary selection belongs to the distribution milestone.
const native = require('./reify.node')

// Explicit exports also make these names available to native Node ESM imports.
exports.HttpClient = native.HttpClient
exports.PreparedPlan = native.PreparedPlan
exports.PreparedSession = native.PreparedSession
exports.cacheKey = native.cacheKey
exports.normalizeTargetJson = native.normalizeTargetJson
exports.induceSchemaJson = native.induceSchemaJson
exports.synthesizeJson = native.synthesizeJson
exports.compileWorkflowJson = native.compileWorkflowJson
exports.renderRequestJson = native.renderRequestJson
