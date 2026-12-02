import { useSyncExternalStore } from "react";

export type SettingsSectionKey =
  | "appearance"
  | "transfer"
  | "network"
  | "devices"
  | "companion";

export interface OverlayStateSnapshot {
  rightDrawerOpen: boolean;
  settingsOpen: boolean;
  settingsInitialSection: SettingsSectionKey;
}

let state: OverlayStateSnapshot = {
  rightDrawerOpen: false,
  settingsOpen: false,
  settingsInitialSection: "appearance",
};

const listeners = new Set<() => void>();

function emitChange() {
  for (const listener of listeners) {
    listener();
  }
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

export function getOverlaySnapshot(): OverlayStateSnapshot {
  return state;
}

export function openRightDrawer(): void {
  if (state.rightDrawerOpen) return;
  state = { ...state, rightDrawerOpen: true };
  emitChange();
}

export function closeRightDrawer(): void {
  if (!state.rightDrawerOpen) return;
  state = { ...state, rightDrawerOpen: false };
  emitChange();
}

export function toggleRightDrawer(): void {
  state = { ...state, rightDrawerOpen: !state.rightDrawerOpen };
  emitChange();
}

export function openSettingsModal(section?: SettingsSectionKey): void {
  const nextSection =
    typeof section === "string" ? section : state.settingsInitialSection;
  if (state.settingsOpen && state.settingsInitialSection === nextSection) return;
  state = {
    ...state,
    settingsOpen: true,
    settingsInitialSection: nextSection,
  };
  emitChange();
}

export function closeSettingsModal(): void {
  if (!state.settingsOpen) return;
  state = { ...state, settingsOpen: false };
  emitChange();
}

export function useSettingsInitialSection(): SettingsSectionKey {
  return useSyncExternalStore(
    subscribe,
    () => state.settingsInitialSection,
    () => "appearance"
  );
}

export function useRightDrawerOpen(): boolean {
  return useSyncExternalStore(
    subscribe,
    () => state.rightDrawerOpen,
    () => false
  );
}

export function useSettingsOpen(): boolean {
  return useSyncExternalStore(
    subscribe,
    () => state.settingsOpen,
    () => false
  );
}

export function useAnyOverlayOpen(): boolean {
  return useSyncExternalStore(
    subscribe,
    () => state.rightDrawerOpen || state.settingsOpen,
    () => false
  );
}
