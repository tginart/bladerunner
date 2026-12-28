/**
 * Purpose: Give the agent settings and chat picker the same model descriptions.
 * Input: Bladerunner IDs and the current agent's permitted pools in priority order.
 * Output: Display text only. The gateway selects the model at the start of a turn.
 */
import { useQuery } from '@tanstack/react-query'

import { hermesApi } from '@/api/client'
import { displayModelName } from '@/lib/model-status-label'

type Routes = {
  agent: string
  last: string | null
  models: Record<string, string>
  modes: Record<string, string[]>
  policy: string | null
  received: number | null
}

export function useModelRoutes(owner: {connectionId?: string; profile?: string}, chat?: string | null) {
  return useQuery({
    queryKey: ['bladerunner-routes', owner.connectionId, owner.profile, chat],
    queryFn: () => hermesApi<Routes>({
      ...owner,
      path: '/api/bladerunner/routes?chat=' + encodeURIComponent(chat ?? '')
    }),
    staleTime: 0,
    retry: false
  })
}

export function modelTitle(id: string): string {
  const model = id.replace(/^bladerunner\//, '')
  if (!model) return ''
  const name = displayModelName(model)
  const host = modelHost(model)
  return host ? name + ' · ' + host : name
}

/**
 * Purpose: Explain automatic selection separately from a fixed model.
 * Input: One saved choice, plus the agent's currently permitted routes.
 * Output: Priority order, offline behavior and any cloud disclosure.
 */
export function modelDescription(id: string, routes?: Routes): string {
  const members = routes?.modes[id]
  if (!members) {
    if (id === 'local-auto') return 'Uses your machines only. Stops if none are available.'
    if (id === 'local-or-codex') return 'May send this chat to OpenAI if your machines are offline.'
    const state = routes?.models[id]
    const location = isCodex(id) ? 'OpenAI cloud via Codex' : modelHost(id) || id
    return [location, state, 'Fixed model'].filter(Boolean).join(' · ')
  }

  const local = members.filter(key => !isCodex(key))
  const cloud = members.find(isCodex)
  const order = local.map(key => modelTitle(key)).join(' → ')
  if (!local.length && !cloud) return 'No approved models for this agent.'
  if (!local.length) return 'Only ' + modelTitle(cloud!) + ' is configured. Sends this chat to OpenAI.'
  if (cloud) {
    return order + ' first. If unavailable, sends this chat to OpenAI via ' + displayModelName(cloud) + '.'
  }
  return order + (local.length === 1 ? ' only. Stops if offline.' : '. First available each turn. No cloud fallback.')
}

function isCodex(id: string): boolean {
  return id.startsWith('openai-codex/')
}

function modelHost(id: string): string {
  if (!id.includes('/')) return ''
  const prefix = id.split('/')[0]
  if (isCodex(id)) return 'Codex'
  if (prefix === 'studio') return 'Mac Studio'
  if (prefix === 'local') return 'Local server'
  return displayModelName(prefix)
}
