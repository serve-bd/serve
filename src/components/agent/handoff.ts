"use client";

/** The last page outside the agent, sent along so "this service" means something. */
let last: string | null = null;
export const rememberPage = (pathname: string) => {
  if (!pathname.startsWith("/agent")) last = pathname;
};
export const lastPage = () => last;

/**
 * A question another page hands over ("Ask agent" on a failed deploy). It stays inside this tab's
 * memory: a link from outside can never make the agent start with somebody else's words.
 */
let question: string | null = null;
export const askAgent = (text: string) => {
  question = text;
};
export const takeQuestion = () => {
  const q = question;
  question = null;
  return q;
};
