/// <reference types="vite/client" />

export interface ProtoApi {
  getMainStartMs: () => Promise<number>
  getMemoryMb: () => Promise<number>
}

declare global {
  interface Window {
    protoApi: ProtoApi
  }
}
