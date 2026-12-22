import { useEffect, useState } from 'react'
import { getCapabilityDetails, type CapabilityDetails } from '@/api/capabilityDetails'

/** Agent-pushed capability details, fetched once per mount. Errors leave it empty. */
export function useCapabilityDetails(token: string | null): Record<string, CapabilityDetails> {
  const [details, setDetails] = useState<Record<string, CapabilityDetails>>({})
  useEffect(() => {
    if (!token) return
    let alive = true
    getCapabilityDetails(token).then(d => { if (alive) setDetails(d) }).catch(() => {})
    return () => { alive = false }
  }, [token])
  return details
}
