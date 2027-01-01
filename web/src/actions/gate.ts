import { callAction } from "@/lib/call-action";

/** A guest's sign-in on the login wall: where to go next, or what went wrong. */
export const guestSignIn = (input: { s: string; h: string; p: string; email: string; password: string }) =>
  callAction<
    | {
        url: string;
      }
    | {
        error: string;
      }
  >("gate/guestSignIn", [input]);
