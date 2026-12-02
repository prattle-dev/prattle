import { useMutation } from '@tanstack/react-query';
import { api } from './client.ts';

/** Deletes the signed-in person's account from this server. */
export const useDeleteAccount = () =>
  useMutation({
    mutationFn: (
    ) =>
      api<{ deleted: true }>('/api/account/delete', {
      }),
  });
