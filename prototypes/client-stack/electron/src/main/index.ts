// Process start, not script start: includes Electron/Chromium boot before this line.
const MAIN_START_MS = Date.now() - process.uptime() * 1000

import { join } from 'path'
import { app, BrowserWindow, ipcMain } from 'electron'

function createWindow(): BrowserWindow {
  const win = new BrowserWindow({
    width: 1280,
    height: 800,
    backgroundColor: '#0f1115',
    webPreferences: {
      preload: join(__dirname, '../preload/index.js'),
      contextIsolation: true,
      nodeIntegration: false,
      sandbox: true
    }
  })

  win.webContents.setWindowOpenHandler(() => ({ action: 'deny' }))
  win.webContents.on('will-navigate', (event) => {
    event.preventDefault()
  })

  if (process.env.ELECTRON_RENDERER_URL) {
    void win.loadURL(process.env.ELECTRON_RENDERER_URL)
  } else {
    void win.loadFile(join(__dirname, '../renderer/index.html'))
  }

  return win
}

app.whenReady().then(() => {
  ipcMain.handle('metrics:get-startup-ms', () => MAIN_START_MS)

  ipcMain.handle('metrics:get-memory-mb', () => {
    const metrics = app.getAppMetrics()
    let totalWorkingSetKb = 0
    for (const proc of metrics) {
      totalWorkingSetKb += proc.memory.workingSetSize
    }
    return Math.round((totalWorkingSetKb / 1024) * 10) / 10
  })

  createWindow()

  app.on('activate', () => {
    if (BrowserWindow.getAllWindows().length === 0) {
      createWindow()
    }
  })
})

app.on('window-all-closed', () => {
  if (process.platform !== 'darwin') {
    app.quit()
  }
})
