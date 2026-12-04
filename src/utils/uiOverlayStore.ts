import { useSyncExternalStore } from "react";
import type { DrawerBrandTab } from "../components/Drives/DriveMountDrawer";

export type SettingsSectionKey =
  | "drives"
  | "appearance"
  | "transfer"
  | "network"
  | "devices"
  | "companion";

export interface OverlayStateSnapshot {
  rightDrawerOpen: boolean;
  settingsOpen: boolean;
  settingsInitialSection: SettingsSectionKey;
  settingsDriveBrand: DrawerBrandTab;
}

let state: OverlayStateSnapshot = {
  rightDrawerOpen: false,
  settingsOpen: false,
  settingsInitialSection: "drives",
  settingsDriveBrand: "aliyun",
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

export function openSettingsModal(
  section?: SettingsSectionKey,
  driveBrand?: DrawerBrandTab
): void {
  const nextSection =
    typeof section === "string" ? section : state.settingsInitialSection;
  const nextBrand = driveBrand ?? state.settingsDriveBrand;
  if (
    state.settingsOpen &&
    state.settingsInitialSection === nextSection &&
    state.settingsDriveBrand === nextBrand
  ) {
    return;
  }
  state = {
    ...state,
    settingsOpen: true,
    settingsInitialSection: nextSection,
    settingsDriveBrand: nextBrand,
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
    () => "drives"
  );
}

export function useSettingsDriveBrand(): DrawerBrandTab {
  return useSyncExternalStore(
    subscribe,
    () => state.settingsDriveBrand,
    () => "aliyun"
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
