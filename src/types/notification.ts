export type ErrorNoticeOptions = {
  prefix?: string;
  fallback?: string;
};

export type ErrorNotice = {
  message: string;
  details: string | null;
};

export type NotifyOptions = {
  openFolder?: (() => void) | null;
  details?: string | null;
};
