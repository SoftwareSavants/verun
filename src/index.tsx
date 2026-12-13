/* @refresh reload */
import 'virtual:uno.css'
// Bundle webfonts so the choice in Settings -> Appearance works regardless of
// what's installed on the user's machine. Variable packages = single woff2
// per family covering the full weight range (Vite copies them to the build).
import '@fontsource-variable/inter/wght.css'
import '@fontsource-variable/jetbrains-mono/wght.css'
import '@fontsource-variable/fira-code/wght.css'
import '@fontsource-variable/cascadia-code/wght.css'
import { render } from 'solid-js/web'

const root = document.getElementById('root')!
const windowType = new URLSearchParams(window.location.search).get('windowType')
if (windowType === 'voice-hud') {
  void import('./components/VoiceHud').then(({ VoiceHudWindow }) => {
    render(() => <VoiceHudWindow />, root)
  })
} else {
  void import('./App').then(({ default: App }) => {
    render(() => <App />, root)
  })
}
