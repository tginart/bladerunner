/**
 * Purpose: Show model readiness for the conversation that owns the menu.
 * Input: The saved session ID and its gateway scope.
 * Output: Origin, last model, local readiness and Codex login status.
 */
import { useStore } from '@nanostores/react'
import { useQuery } from '@tanstack/react-query'

import { $apiRequestScope, capabilityScoped, hermesApi, sessionReadOwnerPin } from '@/api/client'

type Status = {
  agent: string
  last: string | null
  models: Record<string, string>
  modes: Record<string, string[]>
  policy: string | null
  received: number | null
}

export function RouteHealth({ chat }: { chat?: string | null }) {
  const active = useStore($apiRequestScope)
  const owner = chat ? sessionReadOwnerPin(chat) : capabilityScoped(active)
  const query = useQuery({
    queryKey: ['bladerunner-routes', owner.connectionId, owner.profile, chat],
    queryFn: () => hermesApi<Status>({
      ...owner,
      path: '/api/bladerunner/routes?chat=' + encodeURIComponent(chat ?? '')
    }),
    staleTime: 0,
    retry: false
  })
  const data = query.data
  const routes = Object.entries(data?.models ?? {})
  return (
    <section className="border-b border-current/10 px-3 py-2 text-xs leading-5" aria-live="polite">
      {query.isError ? 'Model status unavailable' : query.isFetching ? 'Checking models…' : data && (
        <>
          <strong className="capitalize">{data.agent}</strong>
          {data.last && <span> · Last turn on {data.last}</span>}
          {routes.map(([name, state]) => (
            <div key={name} className="flex flex-wrap justify-between gap-x-2">
              <span className="break-all">{name}</span>
              <span className="opacity-75">{state}</span>
            </div>
          ))}
          {data.modes['local-or-codex']?.some(id => id.startsWith('openai-codex/')) &&
            <p className="opacity-80">Local Or Codex can send chat context to OpenAI.</p>}
          {data.policy && <small className="opacity-70">
            Policy {data.policy.slice(0, 8)} · {data.received && Date.now()/1000 - data.received > 600 ? 'last saved' : 'synced'}
          </small>}
        </>
      )}
    </section>
  )
}
