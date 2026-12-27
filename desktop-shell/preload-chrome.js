"use strict";

const { contextBridge, ipcRenderer } = require("electron");

contextBridge.exposeInMainWorld("kalnorShell", {
  onFocusAddress: (cb) => ipcRenderer.on("shell:focus-address", () => cb()),
  getState: () => ipcRenderer.invoke("shell:get-state"),
  onState: (cb) => {
    if (typeof cb !== "function") return () => {};
    const listener = (_event, state) => cb(state);
    ipcRenderer.on("shell:state", listener);
    return () => ipcRenderer.removeListener("shell:state", listener);
  },
  setSplitRatio: (ratio) => ipcRenderer.invoke("shell:set-split-ratio", ratio),
  newTab: (url) => ipcRenderer.invoke("shell:new-tab", url),
  closeTab: (id) => ipcRenderer.invoke("shell:close-tab", id),
  selectTab: (id) => ipcRenderer.invoke("shell:select-tab", id),
  navigate: (url) => ipcRenderer.invoke("shell:navigate", url),
  back: () => ipcRenderer.invoke("shell:back"),
  forward: () => ipcRenderer.invoke("shell:forward"),
  reload: () => ipcRenderer.invoke("shell:reload"),
  toggleMute: (id) => ipcRenderer.invoke("shell:toggle-mute", id),
  stopAgent: () => ipcRenderer.invoke("shell:stop-agent"),
  connectLogin: url => ipcRenderer.invoke("shell:connect-login", url),
  cancelLogin: () => ipcRenderer.invoke("shell:cancel-login"),
  reconnectKalnor: () => ipcRenderer.invoke("shell:reconnect-kalnor"),
  openDownloads: () => ipcRenderer.invoke("shell:open-downloads")
});
