// Copyright 2024 Shanghai Boyu Information Technology Co., Ltd.
// https://privchat.dev
//
// Author: zoujiaqing <zoujiaqing@gmail.com>
//
// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
//     http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

use crate::rpc::{
    error::{RpcError, RpcResult},
    RpcServiceContext,
};
use serde_json::Value;

/// Identity credentials are exclusively managed by Casdoor.
pub async fn handle(
    _body: Value,
    _services: RpcServiceContext,
    _ctx: crate::rpc::RpcContext,
) -> RpcResult<Value> {
    Err(RpcError::forbidden(
        "请通过 Casdoor 完成密码令牌续期；IM 令牌通过应用后端换取或续期",
    ))
}
