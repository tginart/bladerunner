/**
 * Purpose: Change one model's reasoning level for this agent only.
 * Input: The agent, concrete model ID and its current ACP choices.
 * Output: A saved preference or a return to the Bladerunner default.
 */
import { useMutation, useQueryClient } from '@tanstack/react-query'

import { hermesApi } from '@/api/client'
import { effortLabel, type EffortOptions, type Owner } from '@/lib/model-routes'

type Props = { owner: Owner; model: string; name: string; options: EffortOptions }

export function AgentEffort({ owner, model, name, options }: Props) {
  const client = useQueryClient()
  const save = useMutation({
    mutationFn: (effort: string) => hermesApi({
      ...owner, path: '/api/bladerunner/model-reasoning', method: 'POST',
      body: { model, effort }
    }),
    onSuccess: async () => {
      await Promise.all([
        client.invalidateQueries({ queryKey: ['bladerunner-routes', owner.connectionId, owner.profile] }),
        // The active composer can refer to this same owner through an implicit profile.
        client.invalidateQueries({ queryKey: ['chat-effort'] })
      ])
    }
  })
  return (
    <div className="py-1.5 pl-4" data-testid="agent-effort" data-model={model}>
      <label className="flex flex-col gap-0.5 text-xs text-(--ui-text-secondary)">
        Reasoning
        <select aria-label={'Reasoning for ' + name}
          className="min-w-32 rounded-md border bg-transparent px-2 py-1 text-foreground"
          disabled={save.isPending}
          value={save.isPending ? save.variables : options.agentDefault ?? ''}
          onChange={event => save.mutate(event.currentTarget.value)}>
          <option value="">Inherit · {effortLabel(options.default)}</option>
          {options.levels.map(level => (
            <option key={level} value={level}>{effortLabel(level)}</option>
          ))}
        </select>
      </label>
      {save.isError && <p role="alert" className="text-xs">Could not save. Try again.</p>}
    </div>
  )
}
