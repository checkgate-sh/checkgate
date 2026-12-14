import assert from 'node:assert/strict'
import { mkdir, rename, rm } from 'node:fs/promises'
import { fileURLToPath } from 'node:url'
import { chromium } from 'playwright'

// Screenshots for the README and the docs, from a disposable demo server
// (docker-compose.screenshots.yml, or any empty server started with the
// same setup token). Every name, email and project below is fictitious
// (example.com); no credential is ever shown: tokens are created and never
// displayed, and the capture fails on any browser or API error.
const baseURL = process.env.CHECKGATE_SCREENSHOT_BASE_URL ?? 'http://127.0.0.1:3100'
const output = (process.env.CHECKGATE_SCREENSHOT_OUTPUT
  ?? fileURLToPath(new URL('../../assets/screenshots/', import.meta.url))).replace(/\/$/, '')
const staging = `${output}.capture`
const setupToken = process.env.CHECKGATE_SCREENSHOT_SETUP_TOKEN ?? 'checkgate-screenshot-demo-setup-token'
const workspaceName = 'Vantage Robotics'
const projectName = 'Vantage Mobile'
const password = 'checkgate-screenshot-demo-password'
const admin = { name: 'Juan Dela Cruz', email: 'juan.delacruz@example.com', password }
const editor = { name: 'Maria Santos', email: 'maria.santos@example.com', password }
const viewer = { name: 'Ana Reyes', email: 'ana.reyes@example.com', password }

const flags = [
  { key: 'ai_recommendations', description: 'Personalized product recommendations on the homepage',
    is_enabled: true, rollout_percentage: 100, tags: ['ai', 'mobile'],
    rules: [{ attribute: 'plan', operator: 'equals', values: ['pro', 'enterprise'] }] },
  { key: 'beta_dashboard_v2', description: 'Next-generation fleet dashboard for internal operations',
    is_enabled: false, rollout_percentage: 100, tags: ['beta', 'internal'] },
  { key: 'checkout_provider', description: 'Payment provider for the checkout experience',
    is_enabled: true, rollout_percentage: 100, flag_type: 'string', default_value: 'stripe',
    disabled_value: 'legacy', tags: ['payments'] },
  { key: 'dark_mode', description: 'Dark theme across the mobile app',
    is_enabled: true, rollout_percentage: 60, tags: ['mobile', 'ui'] },
  { key: 'max_upload_size_mb', description: 'Maximum file upload size in megabytes',
    is_enabled: true, rollout_percentage: 100, flag_type: 'integer', default_value: 50,
    disabled_value: 10, tags: ['platform'] },
  { key: 'new_checkout_flow', description: 'Redesigned single-page checkout',
    is_enabled: true, rollout_percentage: 35, tags: ['checkout', 'mobile'],
    rules: [{ attribute: 'region', operator: 'equals', values: ['PH', 'SG'] }],
    prerequisites: [{ flag_key: 'checkout_provider', required_value: 'stripe' }] },
]

const browser = await chromium.launch({
  executablePath: process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE_PATH,
})
try {
  const context = await browser.newContext({
    baseURL, viewport: { width: 1440, height: 1000 }, deviceScaleFactor: 1,
    colorScheme: 'light', reducedMotion: 'reduce', locale: 'en-PH', timezoneId: 'Asia/Manila',
    extraHTTPHeaders: { 'X-Checkgate-Request': 'true' },
  })

  async function api(path, method = 'GET', data, request = context.request, headers = {}) {
    const response = await request.fetch(path, { method, data, headers })
    if (!response.ok()) throw new Error(`${method} ${path}: ${response.status()} ${await response.text()}`)
    return response.status() === 204 ? undefined : response.json()
  }

  const workspace = await api('/api/auth/workspace')
  assert.equal(workspace.is_setup_complete, false,
    'Run against an empty, disposable server: the capture seeds its own demo workspace')
  await api('/api/setup/complete', 'POST', {
    workspace_name: workspaceName, project_name: projectName, ...admin,
  }, context.request, { 'X-Checkgate-Setup-Token': setupToken })

  const project = (await api('/api/projects')).find(p => p.name === projectName)
  assert.ok(project, 'Expected the Vantage Mobile demo project')
  const envPath = `/api/projects/${project.id}/environments`
  const existing = await api(envPath)
  for (const fixture of [
    { name: 'Staging', slug: 'staging', color: '#f59e0b' },
    { name: 'UAT', slug: 'uat', color: '#8b5cf6' },
  ]) {
    if (!existing.some(e => e.slug === fixture.slug)) await api(envPath, 'POST', fixture)
  }
  const environments = await api(envPath)
  const production = environments.find(e => e.slug === 'production')
  assert.ok(production, 'Expected Production')

  for (const env of environments) {
    for (const fixture of flags) {
      const flag = { rules: [], flag_type: 'boolean', owner_email: admin.email, ...fixture }
      if (env.slug !== 'production') {
        if (flag.key === 'new_checkout_flow') flag.rollout_percentage = 100
        if (flag.key === 'dark_mode') flag.rollout_percentage = 100
        if (flag.key === 'beta_dashboard_v2') flag.is_enabled = true
      }
      await api(`/api/environments/${env.id}/flags`, 'POST', flag)
    }
  }
  await api(`/api/environments/${production.id}/flags/dark_mode/scheduled-changes`, 'POST', {
    scheduled_at: new Date(Date.now() + 7 * 86400000).toISOString(),
    patch: { rollout_percentage: 80 },
  })
  await api(`${envPath}/${production.id}/require-approval`, 'POST', { require_approval: true })
  await api(`${envPath}/${production.id}/protected`, 'POST', { protected: true })

  // People, a custom role, a group and the project's access.
  const editorUser = await api('/api/users', 'POST', { ...editor, role: 'editor' })
  const viewerUser = await api('/api/users', 'POST', { ...viewer, role: 'viewer' })
  const releaseManager = await api('/api/roles', 'POST', {
    name: 'Release manager',
    description: 'Changes flags and approves change requests, including in protected environments',
    permissions: ['flag.write', 'flag.write_protected', 'change.approve', 'audit.read'],
  })
  const group = await api('/api/groups', 'POST', {
    name: 'Mobile release team', description: 'Ships the Vantage Mobile app',
  })
  await api(`/api/groups/${group.id}/members`, 'POST', { user_id: editorUser.id })
  await api(`/api/projects/${project.id}/groups/${group.id}`, 'PUT', { role_id: releaseManager.id })
  await api(`/api/projects/${project.id}/members`, 'POST', { user_id: viewerUser.id, role: 'viewer' })

  // Service accounts for automation (tokens are created, never displayed).
  for (const [name, description, role] of [
    ['github-actions', 'Deploy pipeline: proposes flag changes', 'editor'],
    ['terraform', 'Infrastructure as code for flags and segments', 'editor'],
    ['typegen', 'Generates typed flag accessors in CI', 'viewer'],
  ]) {
    const sa = await api('/api/service-accounts', 'POST', { name, description })
    await api(`/api/service-accounts/${sa.id}/projects/${project.id}`, 'PUT', { role })
    await api(`/api/service-accounts/${sa.id}/tokens`, 'POST', { name: 'ci', scope: role === 'viewer' ? 'read_only' : 'read_write', expires_in_days: 90 })
  }

  // The editor proposes changes in the approval-required environment.
  const editorContext = await browser.newContext({
    baseURL, extraHTTPHeaders: { 'X-Checkgate-Request': 'true' },
  })
  try {
    await api('/api/auth/login', 'POST', editor, editorContext.request)
    for (const [key, patch] of [
      ['new_checkout_flow', { rollout_percentage: 75 }],
      ['beta_dashboard_v2', { is_enabled: true }],
      ['ai_recommendations', { description: 'Expand recommendations to all premium customers' }],
    ]) {
      await api(`/api/environments/${production.id}/flags/${key}`, 'PATCH', patch, editorContext.request)
    }
  } finally {
    await editorContext.close()
  }

  for (const fixture of [
    { name: 'Local development', scope: 'read_only', expires_in_days: 30 },
  ]) {
    await api('/api/tokens', 'POST', fixture)
  }

  await context.addInitScript(({ projectId, envId }) => {
    localStorage.setItem('lg_active_project', projectId)
    localStorage.setItem('lg_active_env_id', envId)
    localStorage.setItem('lg_sidebar_collapsed', 'false')
    localStorage.removeItem('lg_sidebar_closed_groups')
  }, { projectId: project.id, envId: production.id })

  const page = await context.newPage()
  const errors = []
  page.on('pageerror', error => errors.push(error.message))
  page.on('response', response => {
    if (response.url().startsWith(`${baseURL}/api/`) && !response.ok()) {
      errors.push(`HTTP ${response.status()}: ${new URL(response.url()).pathname}`)
    }
  })

  async function visit(path, ready) {
    await page.goto(path, { waitUntil: 'networkidle' })
    await ready()
    await page.evaluate(() => document.fonts.ready)
    await page.waitForTimeout(400)
  }

  await rm(staging, { recursive: true, force: true })
  await mkdir(staging, { recursive: true })
  const files = []
  async function capture(file) {
    await page.mouse.move(1439, 999)
    assert.deepEqual(errors, [], 'Fix browser/API errors before publishing screenshots')
    const text = await page.locator('body').innerText()
    assert.doesNotMatch(text, /\b(pat|cgs|sk_live)_[A-Za-z0-9]{16,}/, 'A credential is visible')
    await page.screenshot({ path: `${staging}/${file}`, animations: 'disabled', caret: 'hide' })
    files.push(file)
    console.log(`Captured ${file}`)
  }
  const mainText = text => () => page.locator('main').getByText(text, { exact: true }).first().waitFor()

  await visit('/', mainText('new_checkout_flow'))
  await capture('01-dashboard.png')

  await visit('/flags', mainText('new_checkout_flow'))
  await capture('02-feature-flags.png')

  await visit('/flags?edit=new_checkout_flow', async () => {
    await page.getByRole('dialog').waitFor()
    await page.evaluate(() => window.scrollTo(0, 0))
    await page.waitForTimeout(800)
  })
  await capture('03-flag-editor.png')

  await visit('/change-requests', mainText('new_checkout_flow'))
  await capture('04-change-requests.png')

  await visit('/environments/diff', mainText('new_checkout_flow'))
  await capture('05-environment-diff.png')

  await visit('/account', mainText('Local development'))
  await page.locator('main').getByText('Local development', { exact: true }).first()
    .evaluate(el => el.closest('section, .premium-card, [class*="rounded"]')?.scrollIntoView({ block: 'start' }))
  await page.waitForTimeout(300)
  await capture('06-settings-tokens.png')

  await visit('/environments', mainText('UAT'))
  await capture('07-environments.png')

  await visit('/flags', mainText('new_checkout_flow'))
  await page.getByTitle('Collapse sidebar').click()
  await page.waitForTimeout(400)
  await capture('08-sidebar-collapsed.png')

  await visit('/audit-log', () => page.locator('main tbody tr').nth(3).waitFor())
  await capture('09-audit-log.png')

  await visit('/roles', mainText('Release manager'))
  await capture('10-roles.png')

  await visit('/service-accounts', () => page.locator('main').getByText('terraform').first().waitFor())
  await capture('11-service-accounts.png')

  await visit('/sso', () => page.locator('main h1, main h2').first().waitFor())
  await capture('12-single-sign-on.png')

  // Publish only after every page has loaded and every capture has succeeded.
  await mkdir(output, { recursive: true })
  for (const file of files) await rename(`${staging}/${file}`, `${output}/${file}`)
  console.log(`Updated ${files.length} screenshots in ${output}`)
} finally {
  await browser.close()
  await rm(staging, { recursive: true, force: true })
}
