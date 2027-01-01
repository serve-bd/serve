ALTER TABLE "api_token" ADD COLUMN "previous_hash" text;--> statement-breakpoint
ALTER TABLE "api_token" ADD COLUMN "previous_until" timestamp with time zone;--> statement-breakpoint
ALTER TABLE "api_token" ADD COLUMN "paused_at" timestamp with time zone;--> statement-breakpoint
ALTER TABLE "api_token" ADD COLUMN "paused_by" text;--> statement-breakpoint
ALTER TABLE "api_token" ADD CONSTRAINT "api_token_paused_by_user_id_fk" FOREIGN KEY ("paused_by") REFERENCES "public"."user"("id") ON DELETE set null ON UPDATE no action;