// Fastify plugin imports from a TypeScript CommonJS module (NodeNext): the
// default import, the named import and `require` all register (#83).
import Fastify from 'fastify'
import checkgate, { checkgatePlugin, type CheckgatePluginOptions } from '@checkgate/node-integrations/fastify'
import required = require('@checkgate/node-integrations/fastify')
import { createTestClient } from '@checkgate/node-integrations'

export async function cjsApp(): Promise<void> {
  const client = createTestClient({ 'new-ui': true })
  const app = Fastify()
  const options: CheckgatePluginOptions = { client }
  await app.register(checkgate, options)
  await app.register(checkgatePlugin, { client })
  await app.register(required, { client })
  await app.register(required.checkgatePlugin, { client })
  await app.register(required.default, { client })
  app.get('/', async (request) => ({ on: request.checkgate.isEnabled('new-ui') }))
  required.stopCheckgate(client)
}
