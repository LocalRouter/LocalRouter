import { useEffect, useState, useSyncExternalStore } from 'react'
import { invoke } from '@tauri-apps/api/core'
import { toast } from 'sonner'
import { useTauriListener } from '@/hooks/useTauriListener'
import type { InterceptRule, MonitorIntercept, SetMonitorInterceptRuleParams } from '@/types/tauri-commands'
import { errorMessage } from '@/utils/errors'
import { createIntercept } from '@/utils/monitor-intercept'

/** The active intercept rule of the server, and how to start or stop one. */
export function useMonitorIntercept(): [InterceptRule | null, (rule: InterceptRule | null) => void] {
  const [intercept] = useState(() => createIntercept(
    {
      get: () => invoke<MonitorIntercept | null>('get_monitor_intercept_rule'),
      set: (rule, ruleId) =>
        invoke<string | null>('set_monitor_intercept_rule', { rule, ruleId } satisfies SetMonitorInterceptRuleParams),
    },
    (action, error) => toast.error(`Could not ${action} intercepting: ${errorMessage(error)}`),
  ))

  useEffect(() => {
    intercept.enter()
    return intercept.leave
  }, [intercept])

  const reload = () => { intercept.load().catch(console.error) }
  useTauriListener('monitor-intercept-changed', reload)
  // After a restart of the gateway or a lost connection the rule may be another
  useTauriListener('server-status-changed', reload)

  const rule = useSyncExternalStore(intercept.subscribe, intercept.get, intercept.get)
  return [rule, intercept.change]
}
