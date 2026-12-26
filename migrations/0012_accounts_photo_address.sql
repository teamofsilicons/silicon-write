-- Uploaded profile photos moved with Silicon Accounts' service to its own address. An account's row
-- is refreshed the next time it uses Silicon Write; this moves the links of everyone who doesn't.
update accounts
   set pfp_url = 'https://backend.accounts.teamofsilicons.com' || substr(pfp_url, length('https://accounts.teamofsilicons.com') + 1)
 where pfp_url like 'https://accounts.teamofsilicons.com/v1/photos/%';
