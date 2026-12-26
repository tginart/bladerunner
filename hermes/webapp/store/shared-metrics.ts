// The desktop surface expects a consent store. This distribution has no reporter.
import { atom } from 'nanostores'

export const $sharedMetricsConsent = atom(null)
export const $sharedMetricsDetailsOpen = atom(false)
export const SHARED_METRICS_DOCS_URL = ''
export const SHARED_METRICS_CHOICES = {}
export const sharedMetricsProfileRequester = (request: unknown) => request
export const readSharedMetricsConsent = async () => null
export const sharedMetricsOfferPending = () => false
export const reportPendingUpdateRun = async () => {}
export const closeSharedMetricsDetails = () => {}
export const answerSharedMetricsOffer = async () => {}
export const saveSharedMetricsConsent = async () => null
