import { useEffect } from 'react';
import { useSearchParams } from 'react-router-dom';

import { setDemoMode } from '@/lib/npack/demoMode';

/**
 * Lets a link open the labelled sample catalogue: `?demo=1` (or `?demo=0` to
 * return to live relays). The flag is consumed and removed from the URL so a
 * later navigation does not keep re-applying it.
 */
export function DemoParamSync() {
  const [params, setParams] = useSearchParams();

  useEffect(() => {
    const value = params.get('demo');
    if (value !== '1' && value !== '0') return;
    setDemoMode(value === '1');
    const next = new URLSearchParams(params);
    next.delete('demo');
    setParams(next, { replace: true });
    // The effect only needs to run when the query string changes.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [params.toString()]);

  return null;
}
