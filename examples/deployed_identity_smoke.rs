//! Explicitly provision a test account/group and pass a private fixture file.
//! This tool sends marked test messages only to the supplied test group.
use anyhow::{ensure, Context, Result};
use msgtrans::{ClientEvent, RequestOptions, SendOptions, TransportClient, TransportClientBuilder, WebSocketClientConfig, TcpClientConfig, QuicClientConfig};
use privchat_protocol::{decode_message, encode_message, MessagePayloadEnvelope};
use privchat_protocol::protocol::{AuthorizationRequest, AuthorizationResponse, DeviceType, MessageType, PushMessageRequest, PushMessageResponse, SendMessageRequest, SendMessageResponse, RpcRequest, RpcResponse};
use serde_json::{json,Value};
use std::time::Duration;
type Events=tokio::sync::mpsc::UnboundedReceiver<PushMessageRequest>;

async fn connect(state:&Value,index:usize,transport:&str)->Result<(TransportClient,Events)> {
    let host=state["host"].as_str().context("host")?;
    let pin=state["spki_pin"].as_str().context("pin")?.to_owned();
    let builder=TransportClientBuilder::new();
    let mut client=match transport {
        "tcp"=>builder.protocol(TcpClientConfig::new(&format!("{host}:9001"))?.spki_pins([pin]).connect_timeout(Duration::from_secs(10))).build().await?,
        "quic"=>builder.protocol(QuicClientConfig::new(&format!("{host}:9001"))?.spki_pins([pin]).connect_timeout(Duration::from_secs(10))).build().await?,
        _=>builder.protocol(WebSocketClientConfig::new(&format!("ws://{host}:9080/gate"))?.connect_timeout(Duration::from_secs(10))).build().await?,
    };
    let mut stream=client.events().await?;
    let (tx,rx)=tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Some(event)=stream.next().await {
            let packet=match event {
                ClientEvent::Message(m)=>(m.biz_type(),m.into_payload().to_vec()),
                ClientEvent::Request(r)=>{
                    let kind=r.biz_type();let bytes=r.payload().to_vec();
                    if kind==MessageType::PushMessageRequest as u8 {
                        let ack=PushMessageResponse{succeed:true,message:None};
                        if let Ok(data)=encode_message(&ack) {
                            let _=r.respond_with_options(data,SendOptions::new().biz_type(MessageType::PushMessageResponse as u8)).await;
                        }
                    }
                    (kind,bytes)
                },
                _=>continue,
            };
            if packet.0==MessageType::PushMessageRequest as u8 {
                if let Ok(push)=decode_message::<PushMessageRequest>(&packet.1){let _=tx.send(push);}
            }
        }
    });
    client.connect().await?;
    let session=&state["sessions"][index];
    let mut request=AuthorizationRequest::new();
    request.auth_token=session["access_token"].as_str().context("access token")?.into();
    request.device_info.device_id=session["device_id"].as_str().context("device id")?.into();
    request.device_info.app_id=if index==0 {"web"} else {"pc"}.into();
    request.device_info.device_type=if index==0 {DeviceType::Web} else {DeviceType::Windows};
    request.device_info.device_name="PrivChat deployment verification".into();
    request.client_info.client_type="deployment-smoke".into();request.client_info.version="1.0.0".into();
    let raw=client.request_with_options(encode_message(&request)?.into(),RequestOptions::new().biz_type(MessageType::AuthorizationRequest as u8).timeout(Duration::from_secs(10))).await?;
    let response:AuthorizationResponse=decode_message(&raw)?;
    ensure!(response.success,"{transport} authorization failed: {:?}",response.error_message);
    ensure!(response.user_id==state["user_id"].as_u64(),"Wrong authenticated identity");
    println!("PASS {transport} authenticated device {index}");
    Ok((client,rx))
}
async fn send(client:&TransportClient,uid:u64,group:u64,text:&str,seq:u32)->Result<u64>{
    let mut req=SendMessageRequest::new();req.channel_id=group;req.from_uid=uid;req.client_seq=seq;
    req.local_message_id=(chrono::Utc::now().timestamp_millis() as u64)*1000+u64::from(seq);
    req.payload=encode_message(&MessagePayloadEnvelope{content:text.into(),metadata:None,reply_to_message_id:None,mentioned_user_ids:vec![],message_source:None,links:vec![]})?;
    let raw=client.request_with_options(encode_message(&req)?.into(),RequestOptions::new().biz_type(MessageType::SendMessageRequest as u8).timeout(Duration::from_secs(15))).await?;
    let response:SendMessageResponse=decode_message(&raw)?;
    ensure!(response.reason_code==0,"Send refused: {}",response.reason_code);
    ensure!(response.server_message_id>0,"Missing server message ID");
    println!("PASS send message {}",response.server_message_id);
    Ok(response.server_message_id)
}
async fn receive(events:&mut Events,id:u64,text:&str)->Result<()> {
    tokio::time::timeout(Duration::from_secs(20),async {
        loop {
            let push=events.recv().await.context("push stream closed")?;
            if push.server_message_id==id {
                // The delivery projection currently carries a JSON content envelope
                // inside the FlatBuffers PushMessageRequest (see delivery service).
                let payload:Value=serde_json::from_slice(&push.payload)?;
                ensure!(payload["content"].as_str()==Some(text),"Push content mismatch");
                return Ok::<_,anyhow::Error>(());
            }
        }
    }).await.context("Timed out waiting for peer-device push")??;
    println!("PASS peer device received and acknowledged {id}");Ok(())
}
async fn history(client:&TransportClient,group:u64,ids:&[u64])->Result<()> {
    let req=RpcRequest{route:"message/history/get".into(),body:serde_json::to_vec(&json!({"channel_id":group,"limit":50}))?};
    let raw=client.request_with_options(encode_message(&req)?.into(),RequestOptions::new().biz_type(MessageType::RpcRequest as u8).timeout(Duration::from_secs(10))).await?;
    let resp:RpcResponse=decode_message(&raw)?;ensure!(resp.code==0,"History refused: {}",resp.message);
    let data:Value=serde_json::from_slice(&resp.data.context("history data")?)?;
    let messages=data["messages"].as_array().context("history messages")?;
    for id in ids {ensure!(messages.iter().any(|message|message["message_id"].as_u64()==Some(*id)),"Message {id} missing from history");}
    println!("PASS authenticated history contains all test messages");Ok(())
}
#[tokio::main]
async fn main()->Result<()> {
    let fixture=std::env::args().nth(1).context("Usage: deployed_identity_smoke PRIVATE_FIXTURE.json")?;
    let state:Value=serde_json::from_slice(&std::fs::read(fixture)?)?;
    ensure!(state["name"].as_str().is_some_and(|v|v.starts_with("privchat_test_")),"Test account required");
    if std::env::args().any(|arg|arg=="--quic-only") {
        let (quic,_)=connect(&state,1,"quic").await?;
        quic.disconnect().await?;
        return Ok(());
    }
    let uid=state["user_id"].as_u64().context("uid")?;let group=state["group_id"].as_u64().context("group")?;
    let (ws,mut ws_events)=connect(&state,0,"websocket").await?;
    let (tcp,mut tcp_events)=connect(&state,1,"tcp").await?;
    let first="PrivChat E2E: WebSocket to TLS/TCP";
    let id1=send(&ws,uid,group,first,1).await?;receive(&mut tcp_events,id1,first).await?;
    let second="PrivChat E2E: TLS/TCP to WebSocket";
    let id2=send(&tcp,uid,group,second,2).await?;receive(&mut ws_events,id2,second).await?;
    history(&ws,group,&[id1,id2]).await?;
    tcp.disconnect().await?;
    let (quic,mut quic_events)=match connect(&state,1,"quic").await {
        Ok(connection)=>connection,
        Err(error)=>{
            std::fs::write("reports/2026-12-01-deployed-message-check.json",serde_json::to_vec_pretty(&json!({"user_id":uid,"group_id":group,"message_ids":[id1,id2],"transports_passed":["websocket","tls_tcp"],"bidirectional_delivery":true,"history":true,"quic_error":error.to_string(),"certificate_trust":"TOFU pin; not independently verified"}))?)?;
            let _=ws.disconnect().await;
            return Err(error);
        }
    };
    let third="PrivChat E2E: WebSocket to QUIC";
    let id3=send(&ws,uid,group,third,3).await?;receive(&mut quic_events,id3,third).await?;
    let fourth="PrivChat E2E: QUIC to WebSocket";
    let id4=send(&quic,uid,group,fourth,4).await?;receive(&mut ws_events,id4,fourth).await?;
    history(&quic,group,&[id1,id2,id3,id4]).await?;
    quic.disconnect().await?;ws.disconnect().await?;
    std::fs::write("reports/2026-12-01-deployed-message-check.json",serde_json::to_vec_pretty(&json!({"user_id":uid,"group_id":group,"message_ids":[id1,id2,id3,id4],"transports":["websocket","tls_tcp","quic"],"bidirectional_delivery":true,"history":true,"certificate_trust":"TOFU pin captured from configured server; not independently verified"}))?)?;
    println!("PASS complete multi-transport messaging smoke test");Ok(())
}
