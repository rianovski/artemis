/** The signed-in user as the app hands it to the module. */
export type SessionUser = {
  name?: string;
  role?: string;
  initial?: string;
  [key: string]: unknown;
};
