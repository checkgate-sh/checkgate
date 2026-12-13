import { useId, useState } from 'react'
import { CopyButton, Tabs } from './ui'

// Copyable "install and evaluate" snippets for the first-run experience.
// With `sdkKey` the snippet is ready to paste (shown once, right after setup);
// without it the key is read from CHECKGATE_SDK_KEY, so a key never lands in
// a snippet someone might paste into a repository.

type Lang = 'node' | 'python'

export function quickstartSnippet(lang: Lang, serverUrl: string, flagKey: string, sdkKey?: string): string {
  const key = sdkKey ? `'${sdkKey}'` : null
  if (lang === 'python') {
    return [
      '# pip install checkgate   (not on PyPI yet: build sdks/python from the repository)',
      'import os',
      'from checkgate import CheckgateClient',
      '',
      `client = CheckgateClient("${serverUrl}", ${key ? key.replace(/'/g, '"') : 'os.environ["CHECKGATE_SDK_KEY"]'})`,
      'client.connect(timeout=10)',
      `print(client.is_enabled("${flagKey}", "user-123", {"plan": "pro"}))`,
      'client.close()',
    ].join('\n')
  }
  return [
    '// npm install @checkgate/node',
    "const { CheckgateClient } = require('@checkgate/node')",
    '',
    `const client = new CheckgateClient({ serverUrl: '${serverUrl}', sdkKey: ${key ?? 'process.env.CHECKGATE_SDK_KEY'} })`,
    'client.connect().then(() => {',
    `  console.log(client.isEnabled('${flagKey}', 'user-123', { plan: 'pro' }))`,
    '  client.disconnect()',
    '})',
  ].join('\n')
}

const LANGS = [
  { id: 'node' as const, label: 'Node.js' },
  { id: 'python' as const, label: 'Python' },
]

export default function QuickstartSnippets({ sdkKey, flagKey = 'new-checkout' }: { sdkKey?: string; flagKey?: string }) {
  const [lang, setLang] = useState<Lang>('node')
  const idPrefix = `quickstart${useId().replace(/:/g, '')}`
  const serverUrl = typeof window === 'undefined' ? 'http://localhost:3000' : window.location.origin
  const code = quickstartSnippet(lang, serverUrl, flagKey, sdkKey)

  return (
    <div className="overflow-hidden rounded-xl border border-gray-200" data-testid="quickstart-snippets">
      <div className="flex items-end justify-between gap-2 bg-gray-50 px-3 pt-1">
        <Tabs label="Snippet language" value={lang} onChange={setLang} tabs={LANGS} idPrefix={idPrefix} />
        <CopyButton text={code} label={`Copy ${lang === 'node' ? 'Node.js' : 'Python'} snippet`} className="mb-1.5" />
      </div>
      <div role="tabpanel" id={`${idPrefix}-panel`} aria-labelledby={`${idPrefix}-tab-${lang}`} className="border-t border-gray-200">
        <pre tabIndex={0} className="overflow-x-auto whitespace-pre bg-white p-3 font-mono text-xs text-gray-800">{code}</pre>
      </div>
    </div>
  )
}
