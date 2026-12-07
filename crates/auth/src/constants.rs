// Aurora Launcher's public Microsoft application ID. AURORA_MICROSOFT_CLIENT_ID overrides it for builds using
// another registration. Never use another application's client ID.
pub const CLIENT_ID: &str = match option_env!("AURORA_MICROSOFT_CLIENT_ID") {
    Some(client_id) => client_id,
    None => "c841fb52-a82b-49bd-be84-0e2f56239757",
};
pub const AUTH_URL: &str = "https://login.microsoftonline.com/consumers/oauth2/v2.0/authorize";
pub const TOKEN_URL: &str = "https://login.microsoftonline.com/consumers/oauth2/v2.0/token";
pub const REDIRECT_URL_BASE: &str = "http://localhost:3160";
pub const REDIRECT_URL: &str = "http://localhost:3160/";
pub const SERVER_ADDRESS: &str = "127.0.0.1:3160";
pub const XBOX_AUTHENTICATE_URL: &str = "https://user.auth.xboxlive.com/user/authenticate";
pub const XSTS_AUTHORIZE_URL: &str = "https://xsts.auth.xboxlive.com/xsts/authorize";
pub const MINECRAFT_LOGIN_WITH_XBOX_URL: &str = "https://api.minecraftservices.com/authentication/login_with_xbox";
pub const MINECRAFT_PROFILE_URL: &str = "https://api.minecraftservices.com/minecraft/profile";
