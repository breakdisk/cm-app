-- Migration: 0023 — Identity: which phone numbers are confirmed
--
-- True when the owner entered a code sent to the number, or when staff set it
-- on a login they created. Only confirmed numbers sign in, match push devices
-- and go on the token. The others stay stored and shown.

ALTER TABLE identity.users
    ADD COLUMN IF NOT EXISTS phone_confirmed BOOLEAN NOT NULL DEFAULT FALSE;

-- A login made from a number is confirmed for that number only. The other
-- field logins got theirs from staff.
UPDATE identity.users
   SET phone_confirmed = TRUE
 WHERE phone_number IS NOT NULL
   AND CASE
         WHEN email ~ '^[0-9]+@(customer|driver)\.logisticos\.app$'
           THEN split_part(email, '@', 1) = regexp_replace(phone_number, '[^0-9]', '', 'g')
         ELSE roles && ARRAY['driver', 'hub_scanner']::text[]
       END;
