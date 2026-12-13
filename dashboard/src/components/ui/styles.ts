/**
 * Shared class strings for form controls and surfaces (v0.3.0 M7).
 *
 * One definition per control, so every page looks and behaves the same.
 * Contrast: control borders gray-500 (≥ 3:1, WCAG 1.4.11); body text gray-900/700, secondary text gray-600 (≥ 4.5:1 on
 * white); gray-500 only for large or decorative text.
 */

export const inputClass =
  'block w-full rounded-lg border border-gray-500 bg-white px-3 py-2 text-sm text-gray-900 placeholder:text-gray-500 shadow-sm ' +
  'focus:border-brand-600 focus:outline-none focus:ring-2 focus:ring-brand-600/20 ' +
  'disabled:cursor-not-allowed disabled:bg-gray-50 disabled:text-gray-500 aria-[invalid=true]:border-red-600'

export const selectClass = `${inputClass} pr-8`

export const textareaClass = `${inputClass} font-mono leading-relaxed`

export const labelClass = 'block text-sm font-medium text-gray-800'

export const hintClass = 'mt-1 text-xs text-gray-600'

export const cardClass = 'rounded-xl border border-gray-200 bg-white shadow-sm'

/** A table's header cell. */
export const thClass = 'px-4 py-2.5 text-left text-xs font-semibold uppercase tracking-wide text-gray-600 whitespace-nowrap'

/** A table's body cell. */
export const tdClass = 'px-4 py-3 align-middle text-sm text-gray-800'

export const codeClass = 'rounded bg-gray-100 px-1.5 py-0.5 font-mono text-[0.8125rem] text-gray-800'
