import { render, type RenderOptions } from '@testing-library/react'
import { MemoryRouter } from 'react-router-dom'
import type { ReactElement, ReactNode } from 'react'
import { FeedbackProvider } from '../components/ui'

/**
 * Renders `ui` inside the providers every page needs in the app (router and
 * the confirm/prompt/toast provider). Auth, project and environment contexts
 * are mocked per test file, as before.
 */
export function renderWithProviders(ui: ReactElement, { route = '/', ...options }: RenderOptions & { route?: string } = {}) {
  function Wrapper({ children }: { children: ReactNode }) {
    return (
      <MemoryRouter initialEntries={[route]}>
        <FeedbackProvider>{children}</FeedbackProvider>
      </MemoryRouter>
    )
  }
  return render(ui, { wrapper: Wrapper, ...options })
}
