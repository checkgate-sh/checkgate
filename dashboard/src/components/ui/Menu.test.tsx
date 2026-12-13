import { render, screen } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { describe, it, expect, vi } from 'vitest'
import { MENU_SEPARATOR, RowMenu } from '.'

function setup(extra: { disabled?: boolean } = {}) {
  const edit = vi.fn()
  const archive = vi.fn()
  const remove = vi.fn()
  render(
    <>
      <button>Before</button>
      <RowMenu
        label="More actions for alpha"
        items={[
          { label: 'Rename', onSelect: edit },
          false,
          { label: 'Archive', onSelect: archive, disabled: extra.disabled },
          MENU_SEPARATOR,
          { label: 'Delete', onSelect: remove, tone: 'danger' },
        ]}
      />
      <button>After</button>
    </>,
  )
  return { edit, archive, remove, button: screen.getByRole('button', { name: 'More actions for alpha' }) }
}

describe('RowMenu', () => {
  it('is a menu button that opens a labelled menu of menu items', async () => {
    const { button } = setup()
    expect(button).toHaveAttribute('aria-haspopup', 'menu')
    expect(button).toHaveAttribute('aria-expanded', 'false')
    expect(screen.queryByRole('menu')).not.toBeInTheDocument()
    await userEvent.click(button)
    expect(button).toHaveAttribute('aria-expanded', 'true')
    const menu = screen.getByRole('menu', { name: 'More actions for alpha' })
    expect(button).toHaveAttribute('aria-controls', menu.id)
    expect(screen.getAllByRole('menuitem').map(i => i.textContent)).toEqual(['Rename', 'Archive', 'Delete'])
    expect(screen.getAllByRole('separator')).toHaveLength(1)
    expect(screen.getByRole('menuitem', { name: 'Rename' })).toHaveFocus()
  })

  it('moves with the arrow keys (wrapping), Home and End, and a typed letter', async () => {
    const { button } = setup()
    button.focus()
    await userEvent.keyboard('{ArrowDown}')
    expect(screen.getByRole('menuitem', { name: 'Rename' })).toHaveFocus()
    await userEvent.keyboard('{ArrowDown}')
    expect(screen.getByRole('menuitem', { name: 'Archive' })).toHaveFocus()
    await userEvent.keyboard('{ArrowDown}{ArrowDown}')
    expect(screen.getByRole('menuitem', { name: 'Rename' })).toHaveFocus()
    await userEvent.keyboard('{ArrowUp}')
    expect(screen.getByRole('menuitem', { name: 'Delete' })).toHaveFocus()
    await userEvent.keyboard('{Home}')
    expect(screen.getByRole('menuitem', { name: 'Rename' })).toHaveFocus()
    await userEvent.keyboard('{End}')
    expect(screen.getByRole('menuitem', { name: 'Delete' })).toHaveFocus()
    await userEvent.keyboard('a')
    expect(screen.getByRole('menuitem', { name: 'Archive' })).toHaveFocus()
  })

  it('opens on the last item with ArrowUp', async () => {
    const { button } = setup()
    button.focus()
    await userEvent.keyboard('{ArrowUp}')
    expect(screen.getByRole('menuitem', { name: 'Delete' })).toHaveFocus()
  })

  it('closes on Escape and gives focus back to the button', async () => {
    const { button, edit } = setup()
    await userEvent.click(button)
    await userEvent.keyboard('{Escape}')
    expect(screen.queryByRole('menu')).not.toBeInTheDocument()
    expect(button).toHaveFocus()
    expect(button).toHaveAttribute('aria-expanded', 'false')
    expect(edit).not.toHaveBeenCalled()
  })

  it('runs the chosen item with Enter after returning focus to the button', async () => {
    const { button, archive } = setup()
    let focusedWhenRun: Element | null = null
    archive.mockImplementation(() => { focusedWhenRun = document.activeElement })
    button.focus()
    await userEvent.keyboard('{ArrowDown}{ArrowDown}{Enter}')
    expect(archive).toHaveBeenCalledTimes(1)
    expect(focusedWhenRun).toBe(button)
    expect(screen.queryByRole('menu')).not.toBeInTheDocument()
  })

  it('keeps a disabled item focusable but does not run it', async () => {
    const { button, archive } = setup({ disabled: true })
    await userEvent.click(button)
    const item = screen.getByRole('menuitem', { name: 'Archive' })
    expect(item).toHaveAttribute('aria-disabled', 'true')
    await userEvent.click(item)
    expect(archive).not.toHaveBeenCalled()
    expect(screen.getByRole('menu')).toBeInTheDocument()
  })

  it('closes on a click outside and on Tab', async () => {
    const { button } = setup()
    await userEvent.click(button)
    await userEvent.click(screen.getByRole('button', { name: 'Before' }))
    expect(screen.queryByRole('menu')).not.toBeInTheDocument()
    await userEvent.click(button)
    await userEvent.tab()
    expect(screen.queryByRole('menu')).not.toBeInTheDocument()
  })

  it('renders nothing without items and drops stray separators', () => {
    const { container } = render(<RowMenu label="More" items={[false, MENU_SEPARATOR, null]} />)
    expect(container).toBeEmptyDOMElement()
  })
})
