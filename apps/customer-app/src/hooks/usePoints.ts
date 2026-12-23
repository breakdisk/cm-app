import { useCallback, useEffect, useState } from 'react';
import { useNavigation } from '@react-navigation/native';
import { getMyPoints, type MyPoints } from '../services/api/points';

/** The customer's points, read again when the screen comes back into view. */
export function usePoints() {
  const navigation = useNavigation<any>();
  const [points, setPoints] = useState<MyPoints | null>(null);
  const [failed, setFailed] = useState(false);

  const reload = useCallback(() => {
    getMyPoints()
      .then(p => { setPoints(p); setFailed(false); })
      .catch(() => { setPoints(null); setFailed(true); });
  }, []);

  useEffect(() => {
    reload();
    return navigation?.addListener?.('focus', reload);
  }, [navigation, reload]);

  return { points, failed, reload };
}
