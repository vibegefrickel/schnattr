//! `schnattr login telegram`: QR login approved from the phone (Telegram does not deliver login
//! codes to third-party `api_ids` reliably), with two-step verification via SRP.

#![expect(clippy::print_stdout, reason = "interactive login flow")]

use std::{path::PathBuf, sync::Arc, time::Duration};

use anyhow::{Result, anyhow, bail};
use grammers_client::{Client, SenderPool, tl};
use grammers_session::{
    Session as _,
    types::{PeerAuth, PeerInfo, UpdateState, UpdatesState},
};

use super::session::FileSession;
use crate::prompt::{self, prompt_hidden};

pub(crate) async fn login(session_path: PathBuf, api_id: i32, api_hash: String) -> Result<()> {
    let session = Arc::new(FileSession::open(&session_path)?);
    let SenderPool {
        runner,
        updates: _updates,
        handle,
    } = SenderPool::new(Arc::clone(&session), api_id);
    let client = Client::new(handle.clone());
    let pool_task = tokio::spawn(runner.run());

    let result = sign_in_interactive(&client, &session, api_id, &api_hash).await;

    session.touch();
    session.flush()?;
    handle.thin.quit();
    #[expect(
        clippy::let_underscore_must_use,
        reason = "the pool task ends after `quit`, and its outcome adds nothing to the result of the sign-in"
    )]
    let _ = pool_task.await;
    result?;
    println!("session saved to {}", session_path.display());
    Ok(())
}

pub(super) async fn sign_in_interactive(
    client: &Client,
    session: &FileSession,
    api_id: i32,
    api_hash: &str,
) -> Result<()> {
    if client.is_authorized().await? {
        println!("already signed in");
        return Ok(());
    }
    let authorization = sign_in_qr(client, session, api_id, api_hash).await?;
    complete_login(client, session, authorization).await
}

/// QR login (<https://core.telegram.org/api/qr-login>): the phone approves this session, so no
/// code must arrive. For third-party `api_ids`, Telegram answers `sentCodeTypeApp` and delivers
/// nothing, and a resend fails with `SEND_CODE_UNAVAILABLE`. The function polls
/// `auth.exportLoginToken` until the phone uses the token.
pub(super) async fn sign_in_qr(
    client: &Client,
    session: &FileSession,
    api_id: i32,
    api_hash: &str,
) -> Result<tl::types::auth::Authorization> {
    use tl::enums::auth::LoginToken as LT;

    let mut shown: Option<Vec<u8>> = None;
    loop {
        let request = tl::functions::auth::ExportLoginToken {
            api_id,
            api_hash: api_hash.to_owned(),
            except_ids: Vec::new(),
        };
        let answer = match client.invoke(&request).await {
            Ok(a) => a,
            Err(e) if e.is("SESSION_PASSWORD_NEEDED") => return check_password(client).await,
            Err(e) => bail!("Telegram refused the login: {e}"),
        };
        match answer {
            LT::Token(t) => {
                if shown.as_ref() != Some(&t.token) {
                    let url = login_url(&t.token);
                    println!();
                    prompt::show_qr(
                        "Scan with Telegram on the phone: Settings > Devices > Link Desktop Device",
                        &url,
                    );
                    println!(
                        "Waiting for the phone. If this code expires, a new code appears. To stop, press Ctrl-C…"
                    );
                    shown = Some(t.token);
                }
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
            LT::MigrateTo(m) => {
                println!(
                    "your account lives in data centre {}, reconnecting",
                    m.dc_id
                );
                session
                    .set_home_dc_id(m.dc_id)
                    .await
                    .map_err(|e| anyhow!("cannot save the Telegram session: {e}"))?;
                return match client
                    .invoke(&tl::functions::auth::ImportLoginToken { token: m.token })
                    .await
                {
                    Ok(LT::Success(s)) => signed_in(s),
                    Ok(_) => bail!("Telegram refused the login: unexpected answer"),
                    Err(e) if e.is("SESSION_PASSWORD_NEEDED") => check_password(client).await,
                    Err(e) => bail!("Telegram refused the login: {e}"),
                };
            }
            LT::Success(s) => return signed_in(s),
        }
    }
}

/// The `tg://login` link that the phone scans, shown as a QR code.
pub(super) fn login_url(token: &[u8]) -> String {
    use base64::Engine as _;
    format!(
        "tg://login?token={}",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(token)
    )
}

/// The authorization of an accepted login token. A phone without an account cannot sign in.
pub(super) fn signed_in(
    s: tl::types::auth::LoginTokenSuccess,
) -> Result<tl::types::auth::Authorization> {
    match s.authorization {
        tl::enums::auth::Authorization::Authorization(a) => Ok(a),
        tl::enums::auth::Authorization::SignUpRequired(_) => {
            bail!("this phone has no Telegram account. Sign up in the official app first.")
        }
    }
}

/// Two-step verification (SRP), the same arithmetic that grammers' `check_password` does. The
/// code stays here because it cannot build grammers' password token from a raw sign-in.
pub(super) async fn check_password(client: &Client) -> Result<tl::types::auth::Authorization> {
    use grammers_crypto::two_factor_auth::{calculate_2fa, check_p_and_g};
    use tl::enums::auth::Authorization as A;

    for _ in 0..3 {
        let pw: tl::types::account::Password = client
            .invoke(&tl::functions::account::GetPassword {})
            .await
            .map_err(|e| anyhow!("get password parameters: {e}"))?
            .into();
        let Some(tl::enums::PasswordKdfAlgo::Sha256Sha256Pbkdf2Hmacsha512iter100000Sha256ModPow(
            alg,
        )) = pw.current_algo.as_ref()
        else {
            bail!("unsupported password algorithm. Update grammers.");
        };
        if !check_p_and_g(&alg.p, &alg.g) {
            println!("Telegram sent unusable SRP parameters, asking again");
            continue;
        }
        let hint = pw.hint.as_deref().unwrap_or("none");
        let password = prompt_hidden(&format!("Two-step verification password (hint: {hint}): "))?;
        let (m1, g_a) = calculate_2fa(
            &alg.salt1,
            &alg.salt2,
            &alg.p,
            &alg.g,
            pw.srp_b.clone().unwrap_or_default(),
            pw.secure_random.clone(),
            password.as_bytes(),
        );
        let request = tl::functions::auth::CheckPassword {
            password: tl::enums::InputCheckPasswordSrp::Srp(tl::types::InputCheckPasswordSrp {
                srp_id: pw.srp_id.unwrap_or_default(),
                a: g_a.to_vec(),
                m1: m1.to_vec(),
            }),
        };
        match client.invoke(&request).await {
            Ok(A::Authorization(a)) => return Ok(a),
            Ok(A::SignUpRequired(_)) => bail!("unexpected sign-up request after the password"),
            Err(e) if e.is("PASSWORD_HASH_INVALID") => println!("wrong password"),
            Err(e) => bail!("password check: {e}"),
        }
    }
    bail!("three wrong passwords")
}

/// What grammers does after a successful sign-in: remember who we are and the update state.
pub(super) async fn complete_login(
    client: &Client,
    session: &FileSession,
    auth: tl::types::auth::Authorization,
) -> Result<()> {
    let tl::enums::User::User(user) = auth.user else {
        bail!("Telegram returned an empty user");
    };
    session
        .cache_peer(PeerInfo::User {
            id: user.id,
            auth: user.access_hash.map(PeerAuth::from_hash),
            bot: Some(user.bot),
            is_self: Some(true),
        })
        .await
        .map_err(|e| anyhow!("cannot save the Telegram session: {e}"))?;
    if let Ok(tl::enums::updates::State::State(state)) =
        client.invoke(&tl::functions::updates::GetState {}).await
    {
        session
            .set_update_state(UpdateState::All(UpdatesState {
                pts: state.pts,
                qts: state.qts,
                date: state.date,
                seq: state.seq,
                channels: Vec::new(),
            }))
            .await
            .map_err(|e| anyhow!("cannot save the Telegram session: {e}"))?;
    }
    let name = [user.first_name.as_deref(), user.last_name.as_deref()]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" ");
    println!("signed in as {name}");
    Ok(())
}
