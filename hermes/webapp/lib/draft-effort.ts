/**
 * Purpose: Hold one draft choice until the gateway supplies its chat ID.
 * Input: The current owner and the model that the user chose.
 * Output: One chat-specific write before the first prompt.
 */
import { atom } from 'nanostores'

import { $apiRequestScope, capabilityScoped, hermesApi, profileScopeKey } from '@/api/client'

type Owner = { connectionId?: string; profile?: string }
type Draft = { owner: Owner; model: string; effort: string }
export const $draftEffort = atom<Draft | null>(null)

export function currentDraftEffort() {
  const draft = $draftEffort.get()
  return draft && profileScopeKey(draft.owner) === profileScopeKey($apiRequestScope.get()) ? draft : null
}

export async function bindDraftEffort(draft: Draft, chat: string | null, route: Owner | null) {
  if (!chat) throw new Error('No chat ID for this reasoning choice.')
  if (route && profileScopeKey(route) !== profileScopeKey(draft.owner)) {
    throw new Error('The selected agent changed. Select the reasoning level again.')
  }
  await hermesApi({
    ...capabilityScoped(route ?? draft.owner),
    path: '/api/bladerunner/reasoning', method: 'POST',
    body: { chat, model: draft.model, effort: draft.effort }
  })
  if ($draftEffort.get() === draft) $draftEffort.set(null)
}
