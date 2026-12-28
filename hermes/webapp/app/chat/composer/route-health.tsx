/**
 * Purpose: Explain where the selected agent can send the next message.
 * Input: The chat owner, selected model and menu rows.
 * Output: A shared snapshot for the menu. A turn always checks again.
 */
import { useStore } from '@nanostores/react'
import { createContext, type ReactNode, useContext } from 'react'

import { $apiRequestScope, capabilityScoped, sessionReadOwnerPin } from '@/api/client'
import { modelDescription, modelTitle, useModelRoutes } from '@/lib/model-routes'

const Routes = createContext<ReturnType<typeof useModelRoutes>['data']>(undefined)

export function RouteHealth({ chat, children, model }: {
  chat?: string | null
  children: ReactNode
  model: string
}) {
  const active = useStore($apiRequestScope)
  const pin = chat ? sessionReadOwnerPin(chat) : undefined
  const owner = pin?.connectionId ? pin : capabilityScoped(active)
  const query = useModelRoutes(owner, chat)
  const data = query.data
  const selected = model.replace(/^bladerunner\//, '')
  const members = data?.modes[selected]
  const online = members?.find(id => data?.models[id] === 'Available')
  const preview = online ? modelTitle(online) : undefined
  return (
    <Routes.Provider value={data}>
      <section className="border-b border-current/10 px-3 py-2 text-xs leading-5" aria-live="polite">
        {query.isError ? 'Model status unavailable' : query.isFetching ? 'Checking models…' : data && (
          <>
            <div className="flex items-center justify-between gap-2">
              <strong><span className="capitalize">{data.agent}</span> · Chat model</strong>
              {data.policy && <small className="opacity-70" title={'Policy ' + data.policy}>
                {data.received && Date.now()/1000 - data.received > 600 ? 'Saved policy' : 'Policy synced'}
              </small>}
            </div>
            {preview && <div>Available now · {preview}</div>}
            {data.last && <div className="opacity-75">Last reply · {modelTitle(data.last)}</div>}
            <div className="opacity-75">Set the default in Agents → AI model.</div>
          </>
        )}
      </section>
      {children}
    </Routes.Provider>
  )
}

export function RouteCaption({ id }: { id: string }) {
  const routes = useContext(Routes)
  return (
    <span className="block text-[0.6875rem] font-normal leading-4 whitespace-normal text-(--ui-text-secondary)">
      {modelDescription(id, routes)}
    </span>
  )
}
