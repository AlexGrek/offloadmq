import { apiRequest as request } from './http'

/** One field of an agent-pushed capability details document (docs/capability-details.md). */
export type CapabilityDetailField =
  | { type: 'text'; value: string }
  | { type: 'number'; value: number }
  | { type: 'structural'; value: unknown }
  | {
      type: 'input'
      input: {
        kind: 'numeric' | 'string' | 'choices' | 'numericBounded' | 'stringList' | 'map'
        variants?: unknown[]
        min?: number
        max?: number
      }
      default?: unknown
      description?: string
    }

export interface CapabilityDetails {
  fields?: Record<string, CapabilityDetailField>
}

/** Base capability → details. Empty when no agent publishes any (or OffloadMQ is older). */
export async function getCapabilityDetails(token: string): Promise<Record<string, CapabilityDetails>> {
  const res = await request<{ details: Record<string, CapabilityDetails> }>('/api/capability-details', token)
  return res.details ?? {}
}

/** The input field `key` of `cap`, preferring the task-type-scoped `<taskType>.<key>`. */
export function detailInput(
  details: Record<string, CapabilityDetails>,
  cap: string,
  key: string,
  taskType?: string,
): Extract<CapabilityDetailField, { type: 'input' }> | undefined {
  const fields = details[cap.split('[')[0]]?.fields
  const f = (taskType && fields?.[`${taskType}.${key}`]) || fields?.[key]
  return f?.type === 'input' ? f : undefined
}

/** True when the agent published any details for `cap` (so absent fields mean "unsupported"). */
export function hasDetails(details: Record<string, CapabilityDetails>, cap: string): boolean {
  return !!details[cap.split('[')[0]]?.fields
}
