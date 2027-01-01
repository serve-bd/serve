CREATE TABLE "ci_trust" (
	"id" text PRIMARY KEY NOT NULL,
	"organization_id" text NOT NULL,
	"user_id" text NOT NULL,
	"provider" text NOT NULL,
	"host" text,
	"repository" text NOT NULL,
	"repository_id" text,
	"branch" text,
	"environment" text,
	"scopes" text[] NOT NULL,
	"project_ids" text[],
	"last_used_at" timestamp with time zone,
	"created_at" timestamp with time zone DEFAULT now() NOT NULL
);
--> statement-breakpoint
ALTER TABLE "api_token" ADD COLUMN "ci_trust_id" text;--> statement-breakpoint
ALTER TABLE "ci_trust" ADD CONSTRAINT "ci_trust_organization_id_organization_id_fk" FOREIGN KEY ("organization_id") REFERENCES "public"."organization"("id") ON DELETE cascade ON UPDATE no action;--> statement-breakpoint
ALTER TABLE "ci_trust" ADD CONSTRAINT "ci_trust_user_id_user_id_fk" FOREIGN KEY ("user_id") REFERENCES "public"."user"("id") ON DELETE cascade ON UPDATE no action;--> statement-breakpoint
ALTER TABLE "api_token" ADD CONSTRAINT "api_token_ci_trust_id_ci_trust_id_fk" FOREIGN KEY ("ci_trust_id") REFERENCES "public"."ci_trust"("id") ON DELETE cascade ON UPDATE no action;