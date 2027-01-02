/**
 * Purpose: Expose two small controls for a chat or agent default.
 * Input: The saved choice and the selection callback for this exact owner.
 * Output: A concrete model list or a separate list of routing rules.
 */
import type { ModelOptionProvider } from '@hermes/shared'
import { createContext, type ReactNode, useContext, useEffect } from 'react'

import { usePaneGatedMenu } from '@/app/chat/composer/use-pane-gated-menu'
import { releaseTypingFocus } from '@/components/ui/keyboard-first'
import { Button } from '@/components/ui/button'
import {
  DropdownMenu, DropdownMenuContent, DropdownMenuLabel, DropdownMenuRadioGroup,
  DropdownMenuRadioItem, DropdownMenuSeparator, DropdownMenuTrigger
} from '@/components/ui/dropdown-menu'
import './model-controls.css'
import { ChevronDown, GitBranch } from '@/lib/icons'
import { GROUPS, modelName, modelRows, resolveModel, RULES, ruleRows, type Routes, saveChoice, selection, useModelRoutes } from '@/lib/model-routes'

import type { ModelMenuController } from './model-catalog-menu'

const Routing = createContext(false)

/**
 * Purpose: Keep the routing menu open if the editor tries to take back focus.
 * Input: The current rule label and the menu content for this agent.
 * Output: A trigger and a modal menu that closes with the active pane.
 */
export function RoutingButton({ label, disabled, settings, children }: {
  label: string; disabled: boolean; settings?: boolean; children: ReactNode
}) {
  const { open, setOpen, paneVisible } = usePaneGatedMenu()
  useEffect(() => {
    if (disabled) setOpen(false)
  }, [disabled, setOpen])

  return (
    <DropdownMenu open={open} onOpenChange={next => {
      setOpen(next)
      if (!next && paneVisible && !settings) releaseTypingFocus()
    }}>
      <DropdownMenuTrigger asChild>
        <Button variant="ghost" type="button" disabled={disabled} data-testid="routing-pill"
          aria-label={'Routing · ' + label} title={'Routing · ' + label}
          className="min-h-7 h-(--composer-control-size) shrink-0 gap-1 rounded-md px-1.5 text-xs font-normal text-(--ui-text-secondary)">
          {!settings && <GitBranch className="size-3.5" />}
          <span className={settings ? '' : 'hidden sm:inline'}>{label}</span>
          {settings && <ChevronDown className="size-4" />}
        </Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align={settings ? 'start' : 'end'} side={settings ? 'bottom' : 'top'}
        sideOffset={6} className="w-80"
        onCloseAutoFocus={event => { if (!paneVisible) event.preventDefault() }}>
        <Routing.Provider value>{children}</Routing.Provider>
      </DropdownMenuContent>
    </DropdownMenu>
  )
}

/**
 * Purpose: Permit the user to change the rule and keep the preferred model.
 * Input: A saved selection and the latest approved routes for this agent.
 * Output: Radio items that save one validated choice through the caller.
 */
export function RuleChoices({ value, routes, onChange }: {
  value: string; routes: Routes; onChange: (id: string) => void
}) {
  const { model, rule } = selection(value, routes.modes)
  return (
    <>
      <DropdownMenuLabel>Routing</DropdownMenuLabel>
      <DropdownMenuRadioGroup value={rule}>
        {ruleRows(model, routes).map(row => (
          <DropdownMenuRadioItem key={row.id} value={row.id} disabled={row.disabled}
            className="data-[disabled]:opacity-75" onSelect={() => onChange(saveChoice(model, row.id, routes.modes))}>
            <span className="min-w-0 text-sm [overflow-wrap:anywhere]">
              <strong className="font-medium">{RULES[row.id]}</strong>
              <span className="block whitespace-normal text-xs font-normal text-(--ui-text-secondary)">{row.detail}</span>
            </span>
          </DropdownMenuRadioItem>
        ))}
      </DropdownMenuRadioGroup>
      {routes.last && (
        <div className="border-t border-current/10 px-2 pt-2 pb-1 text-xs text-(--ui-text-secondary)">
          Last reply · {modelName(routes.last)}
        </div>
      )}
    </>
  )
}

type Props = {
  owner: { connectionId?: string; profile?: string }
  controller: ModelMenuController
  provider: ModelOptionProvider
  chat?: string | null
  footer: ReactNode
}

/**
 * Purpose: Share the host's model switch operation between the two controls.
 * Input: The host controller, profile, model catalog and menu footer.
 * Output: Only the open control renders its choices and checks model status.
 */
export function ModelChoices({ owner, controller, provider, chat, footer }: Props) {
  const routing = useContext(Routing)
  const query = useModelRoutes(owner, chat)
  const routes = query.data
  if (!routes) return <DropdownMenuLabel>{query.isError ? 'Model status unavailable' : 'Checking models…'}</DropdownMenuLabel>
  const value = resolveModel(controller.current.model, routes.default)
  const { model, rule } = selection(value, routes.modes)
  const select = (id: string) => {
    if (id !== value) void controller.select(id, provider.slug)
  }
  if (routing) return <RuleChoices value={value} routes={routes} onChange={select} />
  const rows = modelRows(routes)
  return (
    <>
      <div className="px-1 py-0.5" data-testid="model-choices">
        {GROUPS.map(group => {
          const choices = rows.filter(row => row.group === group)
          if (!choices.length) return null
          return (
            <DropdownMenuRadioGroup key={group} value={model} aria-label={group}>
              <DropdownMenuLabel className="px-2 pt-2 text-xs text-(--ui-text-secondary)">{group}</DropdownMenuLabel>
              {choices.map(row => (
                <DropdownMenuRadioItem key={row.id} value={row.id} disabled={row.disabled}
                  textValue={row.label} className="gap-2 py-1 data-[disabled]:opacity-75"
                  onSelect={() => select(saveChoice(row.id, rule, routes.modes))}>
                  <span className="min-w-0 flex-1 whitespace-normal [overflow-wrap:anywhere]">
                    <span className="block text-sm font-medium">{row.label}</span>
                    <span className="block text-xs text-(--ui-text-secondary)">{row.description}</span>
                  </span>
                </DropdownMenuRadioItem>
              ))}
            </DropdownMenuRadioGroup>
          )
        })}
      </div>
      <DropdownMenuSeparator />
      {footer}
    </>
  )
}
