import { describe, test, expect } from 'vitest'
import { render } from '@solidjs/testing-library'

import { ConnectionChip } from './ConnectionChip'

describe('ConnectionChip', () => {
  test('renders Off when companion disabled', () => {
    const { getByText } = render(() => (
      <ConnectionChip enabled={false} connected={false} />
    ))
    expect(getByText('Off')).toBeTruthy()
  })

  test('renders Connecting when enabled but socket not yet up', () => {
    const { getByText } = render(() => (
      <ConnectionChip enabled={true} connected={false} />
    ))
    expect(getByText('Connecting')).toBeTruthy()
  })

  test('renders Connected when enabled and socket is up', () => {
    const { getByText } = render(() => (
      <ConnectionChip enabled={true} connected={true} />
    ))
    expect(getByText('Connected')).toBeTruthy()
  })
})
