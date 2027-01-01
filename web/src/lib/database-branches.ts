export const branchReference = (serviceRefName: string, branch: string, key = "DATABASE_URL") => `\${{${serviceRefName}.branches.${branch}.${key}}}`;
