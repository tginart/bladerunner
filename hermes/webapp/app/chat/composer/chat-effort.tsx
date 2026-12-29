/**
 * Purpose: Show only the effort levels that the agent supports for this model.
 * Input: The current pane, its stored chat ID and the selected model.
 * Output: A chat override or the model default. No profile write occurs here.
 */
import { useStore } from '@nanostores/react'
import { useMutation, useQuery } from '@tanstack/react-query'
import { useEffect } from 'react'

import { $apiRequestScope, capabilityScoped, hermesApi, profileScopeKey, sessionReadOwnerPin } from '@/api/client'
import { useSessionView } from '@/app/chat/session-view'
import { Button } from '@/components/ui/button'
import {
  DropdownMenu, DropdownMenuContent, DropdownMenuLabel, DropdownMenuRadioGroup,
  DropdownMenuRadioItem, DropdownMenuTrigger
} from '@/components/ui/dropdown-menu'
import { $draftEffort } from '@/lib/draft-effort'
import { effortLabel, resolveModel, selection, type Routes } from '@/lib/model-routes'

import { usePaneGatedMenu } from './use-pane-gated-menu'

export function ChatEffort({ id, disabled }: { id: string; disabled: boolean }) {
  const view = useSessionView()
  const chat = useStore(view.$storedId)
  const scope = useStore($apiRequestScope)
  const pin = chat ? sessionReadOwnerPin(chat) : undefined
  const owner = pin?.connectionId ? pin : capabilityScoped(scope)
  const menu = usePaneGatedMenu()
  const draft = useStore($draftEffort)
  const ownDraft = draft && profileScopeKey(owner) === profileScopeKey(draft.owner) ? draft : null
  const query = useQuery({
    queryKey: ['chat-effort', owner.connectionId, owner.profile, chat, id],
    queryFn: () => hermesApi<Pick<Routes, 'default' | 'modes' | 'reasoning' | 'override'>>({
      ...owner, path: '/api/bladerunner/routes?probe=false&chat=' + encodeURIComponent(chat ?? '')
    }),
    enabled: Boolean(id),
    staleTime: 0,
    retry: false
  })
  const data = query.data
  const { model } = selection(resolveModel(id, data?.default), data?.modes)
  const options = data?.reasoning[model]
  const saved = chat ? data?.override : ownDraft
  const override = saved?.model === model && options?.levels.includes(saved.effort) ? saved.effort : ''
  useEffect(() => {
    if (!chat && ownDraft && model && model !== ownDraft.model) $draftEffort.set(null)
  }, [chat, ownDraft, model])
  const save = useMutation({
    mutationFn: async (effort: string) => {
      if (!chat) {
        $draftEffort.set(effort ? { owner, model, effort } : null)
        return
      }
      await hermesApi({
        ...owner, path: '/api/bladerunner/reasoning', method: 'POST',
        body: { chat, model, effort }
      })
    },
    onSuccess: async () => {
      if (chat) await query.refetch()
      menu.setOpen(false)
    }
  })
  if (!options) return null
  const inherited = effortLabel(options.agentDefault ?? options.default)
  const reset = (options.agentDefault ? 'Agent default · ' : 'Model default · ') + inherited
  const title = override
    ? effortLabel(override) + ' · This chat'
    : (options.agentDefault ? 'Agent · ' : 'Default · ') + inherited
  return (
    <DropdownMenu open={menu.open} onOpenChange={menu.setOpen}>
      <DropdownMenuTrigger asChild>
        <Button variant="ghost" type="button" disabled={disabled || save.isPending}
          data-testid="reasoning-pill" aria-label={'Reasoning · ' + title}
          title={'Reasoning · ' + title}
          className="h-(--composer-control-size) shrink-0 px-1.5 text-xs font-normal text-(--ui-text-secondary)">
          {title}
        </Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end" side="top" className="w-56">
        <DropdownMenuLabel>Reasoning for this chat</DropdownMenuLabel>
        <DropdownMenuRadioGroup value={override} onValueChange={effort => save.mutate(effort)}>
          {['', ...options.levels].map(level => (
            <DropdownMenuRadioItem key={level} value={level} disabled={save.isPending}
              onSelect={event => event.preventDefault()}>
              {level ? effortLabel(level) : reset}
            </DropdownMenuRadioItem>
          ))}
        </DropdownMenuRadioGroup>
        {save.isError && <p role="alert" className="px-2 text-xs">Could not save. Check this model and try again.</p>}
      </DropdownMenuContent>
    </DropdownMenu>
  )
}
