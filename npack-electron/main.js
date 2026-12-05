'use strict'

// A desktop window for the npack web store. The store itself is served by the
// npack daemon (`npack daemon --web`) from a random, authenticated loopback
// port; this app only starts that daemon, shows its page and stops it again.

const { app, BrowserWindow, dialog, ipcMain, shell, session } = require('electron')
const { spawn } = require('node:child_process')
const fs = require('node:fs')
const os = require('node:os')
const path = require('node:path')

const STARTUP_TIMEOUT_MS = 20000
const URL_LINE = /npack web store: (http:\/\/127\.0\.0\.1:\d+\/#token=[0-9a-f]+)/

let daemon = null
let quitting = false
let binaryWatch = null
let daemonBinary = null
let daemonBinaryStamp = null
let updatePrompted = false

/** Where to find the npack executable, most specific first. */
function npackCandidates() {
  const exe = path.dirname(app.getPath('exe'))
  return [
    process.env.NPACK_BIN,
    // A user-local .npk install: <prefix>/share/npack-gui/npack-gui next to <prefix>/bin/npack.
    path.resolve(exe, '..', '..', 'bin', 'npack'),
    '/usr/bin/npack',
    '/usr/local/bin/npack',
    path.join(os.homedir(), '.local', 'bin', 'npack'),
  ].filter(Boolean)
}

function findNpack() {
  for (const candidate of npackCandidates()) {
    try {
      fs.accessSync(candidate, fs.constants.X_OK)
      return candidate
    } catch {
      // try the next one
    }
  }
  return 'npack' // fall back to PATH
}

/** A cheap identity for the installed binary; replacing it changes the stamp. */
function binaryStamp(binary) {
  try {
    const info = fs.statSync(binary)
    return `${info.dev}:${info.ino}:${info.size}:${info.mtimeMs}`
  } catch {
    return null
  }
}

/**
 * The web store is served by the daemon that was spawned with this app. An
 * npack update replaces the binary on disk but cannot replace that running
 * process, so offer a restart once the install has had time to finish. Killing
 * the daemon from inside its own post-install would abort the very install that
 * updated npack; this prompt is the safe place to do it.
 */
function watchBinary() {
  if (binaryWatch) clearInterval(binaryWatch)
  binaryWatch = setInterval(() => {
    if (quitting || updatePrompted) return
    const binary = findNpack()
    const stamp = binaryStamp(binary)
    if (!stamp || stamp === daemonBinaryStamp) return
    updatePrompted = true
    const prompt = () => {
      if (quitting) return
      const options = {
        type: 'info',
        title: 'npack updated',
        message: 'A newer npack is installed.',
        detail: 'The running service is still the previous version. Restart the app to use the new one.',
        buttons: ['Restart now', 'Later'],
        defaultId: 0,
        cancelId: 1,
      }
      const shown = mainWindow && !mainWindow.isDestroyed()
        ? dialog.showMessageBox(mainWindow, options)
        : dialog.showMessageBox(options)
      shown.then(({ response }) => {
        if (response === 0) {
          app.relaunch()
          app.quit()
        } else {
          // Acknowledge this replacement so "Later" does not nag every few
          // seconds; a later update changes the stamp again.
          daemonBinaryStamp = stamp
          updatePrompted = false
        }
      })
    }
    // The install that replaced the binary may still be committing; give it
    // time before putting a dialog over the app.
    setTimeout(prompt, 8000)
  }, 5000)
  binaryWatch.unref?.()
}

/** Starts `npack daemon --web` on a free port and resolves with its launch URL. */
function startDaemon() {
  return new Promise((resolve, reject) => {
    const runtime = process.env.XDG_RUNTIME_DIR || os.tmpdir()
    // Its own socket, so it never fights a web-enabled npackd started elsewhere.
    const socket = path.join(runtime, `npackd-gui-${process.pid}.sock`)
    const binary = findNpack()
    daemonBinary = binary
    daemonBinaryStamp = binaryStamp(binary)
    let output = ''
    let settled = false
    const finish = (error, url) => {
      if (settled) return
      settled = true
      clearTimeout(timer)
      error ? reject(error) : resolve(url)
    }

    daemon = spawn(binary, ['daemon', '--web', '--web-port', '0', '--socket', socket], {
      stdio: ['ignore', 'ignore', 'pipe'],
    })
    const timer = setTimeout(
      () => finish(new Error(`npack did not start within ${STARTUP_TIMEOUT_MS / 1000} seconds.\n\n${output}`)),
      STARTUP_TIMEOUT_MS
    )
    daemon.stderr.setEncoding('utf8')
    daemon.stderr.on('data', (chunk) => {
      output = (output + chunk).slice(-4000)
      const match = URL_LINE.exec(output)
      if (match) finish(null, match[1])
    })
    daemon.on('error', (error) =>
      finish(new Error(`Could not run "${binary}": ${error.message}\n\nInstall the npack package, or set NPACK_BIN.`))
    )
    daemon.on('exit', (code, signal) => {
      finish(new Error(`npack exited early (${signal || code}).\n\n${output}`))
      if (!quitting) {
        dialog.showErrorBox('npack stopped', `The npack service exited unexpectedly (${signal || code}).`)
        app.quit()
      }
      try {
        fs.unlinkSync(socket)
      } catch {
        // already gone
      }
    })
  })
}

function stopDaemon() {
  quitting = true
  if (daemon && daemon.exitCode === null) daemon.kill('SIGTERM')
}

/**
 * Small, non-secret GUI preferences (currently only the sidebar state).
 *
 * The store page is served from a new random loopback port on every launch, so
 * its localStorage is a different origin each time. Persisting here, in the
 * app's userData directory, is what makes a preference survive a restart.
 */
function guiSettingsPath() {
  return path.join(app.getPath('userData'), 'gui-settings.json')
}

function readGuiSettings() {
  try {
    const value = JSON.parse(fs.readFileSync(guiSettingsPath(), 'utf8'))
    return value && typeof value === 'object' && !Array.isArray(value) ? value : {}
  } catch {
    return {}
  }
}

function writeGuiSettings(settings) {
  try {
    const file = guiSettingsPath()
    fs.mkdirSync(path.dirname(file), { recursive: true })
    const temporary = `${file}.${process.pid}.tmp`
    fs.writeFileSync(temporary, JSON.stringify(settings, null, 2))
    fs.renameSync(temporary, file)
  } catch (error) {
    // A preference that cannot be saved must never stop the window from opening.
    console.warn('npack: could not save GUI settings:', error.message)
  }
}

// Synchronous read so the first paint already has the right sidebar width,
// and an asynchronous write because nothing waits for a preference save.
ipcMain.on('npack-gui:get-rail-collapsed', (event) => {
  event.returnValue = readGuiSettings().railCollapsed === true
})
ipcMain.on('npack-gui:set-rail-collapsed', (_event, collapsed) => {
  writeGuiSettings({ ...readGuiSettings(), railCollapsed: collapsed === true })
})

function createWindow(launchUrl) {
  const origin = new URL(launchUrl).origin
  const window = new BrowserWindow({
    width: 1100,
    height: 760,
    minWidth: 640,
    minHeight: 480,
    title: 'npack',
    backgroundColor: '#14161a',
    autoHideMenuBar: true,
    webPreferences: {
      preload: path.join(__dirname, 'preload.js'),
      contextIsolation: true,
      nodeIntegration: false,
      sandbox: true,
      webSecurity: true,
    },
  })
  window.removeMenu()

  // Only the store's own page may load here; everything else opens in the
  // user's browser (web links only) and never inside this window.
  const external = (url) => {
    try {
      const parsed = new URL(url)
      if (parsed.protocol === 'https:' || parsed.protocol === 'http:') shell.openExternal(url)
    } catch {
      // ignore malformed URLs
    }
  }
  window.webContents.setWindowOpenHandler(({ url }) => {
    external(url)
    return { action: 'deny' }
  })
  window.webContents.on('will-navigate', (event, url) => {
    if (new URL(url).origin !== origin) {
      event.preventDefault()
      external(url)
    }
  })
  window.loadURL(launchUrl)
  return window
}

const gotLock = app.requestSingleInstanceLock()
if (!gotLock) {
  app.quit()
} else {
  app.setDesktopName('io.npack.Gui.desktop')
  let mainWindow = null
  app.on('second-instance', () => {
    if (mainWindow) {
      if (mainWindow.isMinimized()) mainWindow.restore()
      mainWindow.focus()
    }
  })
  app.on('before-quit', () => {
    if (binaryWatch) clearInterval(binaryWatch)
    stopDaemon()
  })
  app.on('window-all-closed', () => app.quit())
  process.on('exit', stopDaemon)
  for (const signal of ['SIGTERM', 'SIGINT', 'SIGHUP']) process.on(signal, () => app.quit())

  app.whenReady().then(async () => {
    // The store needs no device or notification access.
    session.defaultSession.setPermissionRequestHandler((_wc, _permission, callback) => callback(false))
    try {
      const url = await startDaemon()
      mainWindow = createWindow(url)
      watchBinary()
    } catch (error) {
      dialog.showErrorBox('npack could not start', String(error.message || error))
      app.quit()
    }
  })
}
