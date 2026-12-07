import { contextBridge, ipcRenderer } from 'electron'

export interface ProtoApi {
  getMainStartMs: () => Promise<number>
  getMemoryMb: () => Promise<number>
}

const api: ProtoApi = {
  getMainStartMs: () => ipcRenderer.invoke('metrics:get-startup-ms'),
  getMemoryMb: () => ipcRenderer.invoke('metrics:get-memory-mb')
}

contextBridge.exposeInMainWorld('protoApi', api)
