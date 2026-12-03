-- Service accounts: users that an org admin creates for agents and
-- automation. They never sign in; an org admin issues and revokes their
-- access tokens. `service_org_id` names the one organization that owns the
-- account, which is also the only one it can be a member of.

ALTER TABLE users ADD COLUMN service_org_id uuid REFERENCES organizations (id);
CREATE INDEX users_service_org_idx ON users (service_org_id) WHERE service_org_id IS NOT NULL;

-- A service account has no Google identity to sign in with.
ALTER TABLE users ADD CONSTRAINT users_service_no_google
    CHECK (service_org_id IS NULL OR google_sub IS NULL);

-- The handlers check the same; this holds whatever path writes a membership.
-- An admin could hand itself any role, and a member of two organizations
-- would carry one credential across the tenant boundary.
CREATE FUNCTION nanace_service_account_membership() RETURNS trigger
    LANGUAGE plpgsql AS $$
DECLARE
    owner uuid;
BEGIN
    SELECT service_org_id INTO owner FROM users WHERE id = NEW.user_id;
    IF owner IS NOT NULL AND (owner <> NEW.org_id OR NEW.role = 'admin') THEN
        RAISE EXCEPTION 'a service account is a non-admin member of its own organization only';
    END IF;
    RETURN NEW;
END $$;

CREATE TRIGGER org_members_service_account BEFORE INSERT OR UPDATE ON org_members
    FOR EACH ROW EXECUTE FUNCTION nanace_service_account_membership();
CREATE TRIGGER team_members_service_account BEFORE INSERT OR UPDATE ON team_members
    FOR EACH ROW EXECUTE FUNCTION nanace_service_account_membership();
