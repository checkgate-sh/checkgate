import { render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { describe, it, expect, vi } from 'vitest'
import { useState } from 'react'
import { Dialog, FeedbackProvider, IconButton, Pagination, SecretReveal, Toggle, useConfirm, usePrompt, useToast } from '.'
import { ContextSwitcher } from '../ContextSwitcher'

function DialogHarness() {
  const [open, setOpen] = useState(false)
  return (
    <>
      <button onClick={() => setOpen(true)}>Open it</button>
      <Dialog open={open} onClose={() => setOpen(false)} title="Edit thing" footer={<button>Save</button>}>
        <label htmlFor="n">Name</label>
        <input id="n" />
      </Dialog>
    </>
  )
}

describe('Dialog', () => {
  it('is a labelled modal that traps focus, closes on Escape and returns focus', async () => {
    render(<DialogHarness />)
    const opener = screen.getByRole('button', { name: 'Open it' })
    await userEvent.click(opener)
    const dialog = screen.getByRole('dialog', { name: 'Edit thing' })
    expect(dialog).toHaveAttribute('aria-modal', 'true')
    expect(screen.getByLabelText('Name')).toHaveFocus()
    // Tab cycles inside: input → Close → Save? (DOM order: Close, input, Save)
    await userEvent.tab()
    expect(within(dialog).getByRole('button', { name: 'Save' })).toHaveFocus()
    await userEvent.tab()
    expect(within(dialog).getByRole('button', { name: 'Close' })).toHaveFocus()
    await userEvent.tab({ shift: true })
    expect(within(dialog).getByRole('button', { name: 'Save' })).toHaveFocus()
    await userEvent.keyboard('{Escape}')
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument()
    expect(opener).toHaveFocus()
  })
})

function ConfirmHarness({ onResult }: { onResult: (v: unknown) => void }) {
  const confirm = useConfirm()
  const prompt = usePrompt()
  const toast = useToast()
  return (
    <>
      <button onClick={async () => onResult(await confirm({ title: 'Delete flag checkout?', tone: 'danger', confirmLabel: 'Delete flag' }))}>Delete</button>
      <button onClick={async () => onResult(await prompt({ title: 'Reject request', inputLabel: 'Reason', optional: false }))}>Reject</button>
      <button onClick={() => toast.error('It failed')}>Fail</button>
    </>
  )
}

describe('feedback', () => {
  it('confirm resolves true/false; a destructive one focuses Cancel', async () => {
    const onResult = vi.fn()
    render(<FeedbackProvider><ConfirmHarness onResult={onResult} /></FeedbackProvider>)
    await userEvent.click(screen.getByRole('button', { name: 'Delete' }))
    const dialog = screen.getByRole('dialog', { name: 'Delete flag checkout?' })
    expect(within(dialog).getByRole('button', { name: 'Cancel' })).toHaveFocus()
    await userEvent.click(within(dialog).getByRole('button', { name: 'Delete flag' }))
    await waitFor(() => expect(onResult).toHaveBeenLastCalledWith(true))
    await userEvent.click(screen.getByRole('button', { name: 'Delete' }))
    await userEvent.keyboard('{Escape}')
    await waitFor(() => expect(onResult).toHaveBeenLastCalledWith(false))
  })

  it('prompt requires a value when not optional and resolves it', async () => {
    const onResult = vi.fn()
    render(<FeedbackProvider><ConfirmHarness onResult={onResult} /></FeedbackProvider>)
    await userEvent.click(screen.getByRole('button', { name: 'Reject' }))
    const ok = screen.getByRole('button', { name: 'OK' })
    expect(ok).toHaveAttribute('aria-disabled', 'true')
    await userEvent.type(screen.getByLabelText('Reason'), ' too risky ')
    await userEvent.click(ok)
    await waitFor(() => expect(onResult).toHaveBeenLastCalledWith('too risky'))
  })

  it('error toasts are announced as alerts and stay until dismissed', async () => {
    render(<FeedbackProvider><ConfirmHarness onResult={() => undefined} /></FeedbackProvider>)
    await userEvent.click(screen.getByRole('button', { name: 'Fail' }))
    expect(screen.getByRole('alert')).toHaveTextContent('It failed')
    await userEvent.click(screen.getByRole('button', { name: 'Dismiss notification' }))
    expect(screen.queryByRole('alert')).not.toBeInTheDocument()
  })
})

describe('small parts', () => {
  it('Pagination says where you are and pages', async () => {
    const onChange = vi.fn()
    render(<Pagination offset={50} pageSize={50} count={50} total={230} noun="users" onChange={onChange} />)
    expect(screen.getByText('Showing 51–100 of 230 users')).toBeInTheDocument()
    await userEvent.click(screen.getByRole('button', { name: /Next/ }))
    expect(onChange).toHaveBeenCalledWith(100)
    await userEvent.click(screen.getByRole('button', { name: /Previous/ }))
    expect(onChange).toHaveBeenCalledWith(0)
  })

  it('Pagination states a server truncation', () => {
    render(<Pagination offset={0} pageSize={50} count={50} total={10000} truncatedAt={10000} noun="grants" onChange={() => undefined} />)
    expect(screen.getByText(/server stopped at 10,000/)).toBeInTheDocument()
  })

  it('IconButton has its label as accessible name; Toggle is a switch', async () => {
    const onChange = vi.fn()
    render(<><IconButton label="Delete flag checkout" icon={<span>x</span>} /><Toggle checked={false} onChange={onChange} label="Enable checkout" /></>)
    expect(screen.getByRole('button', { name: 'Delete flag checkout' })).toBeInTheDocument()
    const sw = screen.getByRole('switch', { name: 'Enable checkout' })
    expect(sw).toHaveAttribute('aria-checked', 'false')
    await userEvent.click(sw)
    expect(onChange).toHaveBeenCalledWith(true)
  })

  it('SecretReveal does not put the secret in a live region', () => {
    render(<SecretReveal title="Token created" value="cgs_secret_value" kind="token" onDismiss={() => undefined} />)
    const status = screen.getByRole('status')
    expect(status).toHaveTextContent('Token created')
    expect(status).not.toHaveTextContent('cgs_secret_value')
    expect(screen.getByText('cgs_secret_value')).toBeInTheDocument()
  })
})

describe('ContextSwitcher', () => {
  it('works from the keyboard as a listbox', async () => {
    const onChange = vi.fn()
    render(
      <ContextSwitcher
        label="Environment"
        value="dev"
        onChange={onChange}
        options={[{ id: 'dev', label: 'Development' }, { id: 'stg', label: 'Staging' }, { id: 'prod', label: 'Production' }]}
      />,
    )
    const button = screen.getByRole('button', { name: /Environment/ })
    expect(button).toHaveAttribute('aria-haspopup', 'listbox')
    button.focus()
    await userEvent.keyboard('{ArrowDown}')
    const list = screen.getByRole('listbox')
    expect(button).toHaveAttribute('aria-expanded', 'true')
    expect(screen.getByRole('option', { name: /Development/ })).toHaveAttribute('aria-selected', 'true')
    await userEvent.keyboard('{End}{Enter}')
    expect(onChange).toHaveBeenCalledWith('prod')
    expect(list).not.toBeInTheDocument()
    expect(button).toHaveFocus()
    await userEvent.click(button)
    await userEvent.keyboard('s{Enter}')
    expect(onChange).toHaveBeenLastCalledWith('stg')
    await userEvent.click(button)
    await userEvent.keyboard('{Escape}')
    expect(screen.queryByRole('listbox')).not.toBeInTheDocument()
  })
})
