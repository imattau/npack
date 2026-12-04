'use strict'

// The store page is served from a different random loopback port on every
// launch, so its localStorage cannot carry a preference across restarts. This
// preload exposes the small GUI state that the main process persists in the
// app's userData directory.
const { contextBridge, ipcRenderer } = require('electron')

let initialRailCollapsed = false
try {
  initialRailCollapsed = ipcRenderer.sendSync('npack-gui:get-rail-collapsed') === true
} catch {
  // Fall back to the page's localStorage if the main process is unavailable.
}

contextBridge.exposeInMainWorld('npackGui', {
  initialRailCollapsed,
  setRailCollapsed: (collapsed) => {
    try {
      ipcRenderer.send('npack-gui:set-rail-collapsed', collapsed === true)
    } catch {
      // A preference that cannot be saved must not break the page.
    }
  },
})
