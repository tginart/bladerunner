// Keep the UI event interface inert. No event log, timestamps, or transport.
import { atom } from 'nanostores'

export const $desktopMetricsGate = atom('off')
export const ACTIVE_IDLE_GAP_MS = 300000
export const DESKTOP_BUTTON_ACTIONS = {}
export const desktopMetricsEnabled = () => false
export const captureDesktopMetricsGate = async () => async () => false
export const trackDesktopVisibleTime = () => ignore
export const migrateDesktopMetricsForProfile = async () => {}
export const configPatchKeys = () => []
export const settingsArea = () => null
export const routeArea = () => null
export const noticeIdForToast = () => null
export const slowFrameBucket = () => null
export const longFrameBucket = () => null
export const appearanceModeState = () => null
export const interfaceModeState = () => null

function ignore() {}

export {
  ignore as recordFeatureUse,
  ignore as noteAreaClosed,
  ignore as trackArea,
  ignore as trackFlow,
  ignore as completeFlow,
  ignore as noteBackendDrop,
  ignore as noteBackendExited,
  ignore as cancelPendingBackendDrop,
  ignore as recordFriction,
  ignore as recordDislike,
  ignore as recordSettingsSaved,
  ignore as recordFeatureToggle,
  ignore as recordAction,
  ignore as noteInteraction,
  ignore as noteMessageSent,
  ignore as recordLongFrames,
  ignore as setDesktopBotCount,
  ignore as recordOnboarding,
  ignore as closeOnboardingStep,
  ignore as flushDesktopMetrics,
  ignore as bindDesktopMetrics,
  ignore as dropDesktopMetricsForProfile,
  ignore as tickDesktopMetrics
}
