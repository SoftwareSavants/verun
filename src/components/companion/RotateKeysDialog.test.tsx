import { describe, test, expect, beforeEach, vi } from 'vitest'
import { render, fireEvent, waitFor } from '@solidjs/testing-library'

const rotateMock = vi.fn()

vi.mock('../../lib/ipc', () => ({
  companionRotateIdentity: () => rotateMock(),
}))

vi.mock('../../store/ui', () => ({ addToast: vi.fn() }))

import { RotateKeysDialog } from './RotateKeysDialog'

describe('RotateKeysDialog', () => {
  beforeEach(() => {
    rotateMock.mockReset().mockResolvedValue({ status: 'rotated', signingPkB64: 'AAA' })
  })

  test('confirm calls companion_rotate_identity and emits onRotated', async () => {
    const onRotated = vi.fn()
    const onClose = vi.fn()
    const { getByText } = render(() => (
      <RotateKeysDialog open={true} onClose={onClose} onRotated={onRotated} />
    ))
    fireEvent.click(getByText('Rotate keys'))
    await waitFor(() => expect(rotateMock).toHaveBeenCalled())
    await waitFor(() => expect(onRotated).toHaveBeenCalled())
    await waitFor(() => expect(onClose).toHaveBeenCalled())
  })

  test('Cancel dismisses without calling rotate', () => {
    const onClose = vi.fn()
    const { getByText } = render(() => (
      <RotateKeysDialog open={true} onClose={onClose} />
    ))
    fireEvent.click(getByText('Cancel'))
    expect(rotateMock).not.toHaveBeenCalled()
    expect(onClose).toHaveBeenCalled()
  })
})
