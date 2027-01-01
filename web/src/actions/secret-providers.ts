import { type ActionResult, callAction } from "@/lib/call-action";

export const createSecretProvider = (input: {
  name: string;
  kind: "vault" | "infisical" | "doppler" | "aws-secrets" | "aws-parameters";
  config: {
    url?: string;
    mount?: string;
    kvVersion?: 2 | 1;
    namespace?: string;
    projectId?: string;
    environment?: string;
    project?: string;
    config?: string;
    region?: string;
  };
  /** Empty fields keep what is stored, so editing never needs the token again. */
  credentials: Record<string, string>;
  access: {
    projectIds: string[];
    environmentIds: string[];
  };
}) =>
  callAction<
    ActionResult<{
      id: string;
    }>
  >("secret-providers/createSecretProvider", [input]);

export const updateSecretProvider = (
  id: string,
  input: {
    name: string;
    kind: "vault" | "infisical" | "doppler" | "aws-secrets" | "aws-parameters";
    config: {
      url?: string;
      mount?: string;
      kvVersion?: 2 | 1;
      namespace?: string;
      projectId?: string;
      environment?: string;
      project?: string;
      config?: string;
      region?: string;
    };
    /** Empty fields keep what is stored, so editing never needs the token again. */
    credentials: Record<string, string>;
    access: {
      projectIds: string[];
      environmentIds: string[];
    };
  },
) => callAction<ActionResult>("secret-providers/updateSecretProvider", [id, input]);

export const deleteSecretProvider = (id: string) => callAction<ActionResult>("secret-providers/deleteSecretProvider", [id]);

/** Check a provider: the form's values before saving (`id` fills in stored credentials), or a saved one. */
export const testSecretProvider = (
  input: {
    name: string;
    kind: "vault" | "infisical" | "doppler" | "aws-secrets" | "aws-parameters";
    config: {
      url?: string;
      mount?: string;
      kvVersion?: 2 | 1;
      namespace?: string;
      projectId?: string;
      environment?: string;
      project?: string;
      config?: string;
      region?: string;
    };
    /** Empty fields keep what is stored, so editing never needs the token again. */
    credentials: Record<string, string>;
    access: {
      projectIds: string[];
      environmentIds: string[];
    };
  },
  id?: string,
) =>
  callAction<
    ActionResult<{
      message: string;
    }>
  >("secret-providers/testSecretProvider", [input, id]);
