import { firstValueFrom } from 'rxjs';
import { getBackendSrv } from '@grafana/runtime';
import type { Level } from './links';

export interface Spec {
  policyRef: { name: string };
  reason?: string;
  service: string;
  level: string;
  when?: string;
  duration?: string;
}

export interface Override {
  name: string;
  created: string;
  spec: Spec;
  status?: {
    phase?: 'Pending' | 'PendingApproval' | 'Active' | 'Ended' | 'Denied';
    message?: string;
    expiresAt?: string;
    endedAt?: string;
    instances?: number;
    confirmed?: number;
    problem?: string;
    added?: number;
    removed?: number;
    skipped?: number;
  };
  by: string;
  mine: boolean;
}

export interface Policy {
  name: string;
  spec: {
    services?: string[];
    maxLevel: Level;
    minLevel: Level;
    except?: string[];
    duration: { default: string; max: string };
    approval: { mode: 'Automatic' | 'Required' };
  };
  services: Array<{ name: string; instances: number; usual?: string }>;
}

export interface Namespace {
  /** Its cluster and name, which are also its path. */
  id: string;
  cluster: string;
  name: string;
  /** Null for who may not set a level there. */
  policies: Policy[] | null;
  overrides: Override[];
}

const call = async <T>(method: string, path: string, data?: unknown): Promise<T> => {
  try {
    const url = `/api/plugins/hardbyte-hitari-app/resources/${path}`;
    const answer = await firstValueFrom(getBackendSrv().fetch<T>({ method, url, data, showErrorAlert: false }));
    return answer.data;
  } catch (error) {
    const { data, statusText } = error as { data?: { message?: string }; statusText?: string };
    throw new Error(data?.message ?? statusText ?? 'Grafana does not answer');
  }
};

export const state = async () => {
  type Answer = { namespaces: Namespace[]; problems: Array<{ cluster: string; message: string }> };
  const { namespaces, problems } = await call<Answer>('GET', 'state');
  return { namespaces: namespaces.map((namespace) => ({ ...namespace, id: `${namespace.cluster}/${namespace.name}` })), problems };
};
export const setLevel = (id: string, spec: Spec) =>
  call<{ name: string }>('POST', `${id}/overrides`, spec);
export const end = (id: string, name: string) => call('DELETE', `${id}/overrides/${name}`);
export const decide = (id: string, name: string, approved: boolean) =>
  call('POST', `${id}/overrides/${name}/decision`, { approved });
