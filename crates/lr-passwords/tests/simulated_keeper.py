"""The real Keeper Commander with an account that exists only here.

Only what its server would answer is made up: a computer that has to be
approved, two-step login, and a vault of two records. Everything it asks and
prints is its own. What it knows is in files next to this one.
"""

import json
import os
import sys
import types

HERE = os.path.dirname(os.path.abspath(__file__))
# Nothing of the user's own Commander is read or changed.
os.environ.update(HOME=HERE, USERPROFILE=HERE, KEEPER_CONFIG_STORAGE="file")

from keepercommander import api, crypto
from keepercommander import loginv3
from keepercommander.config_storage import loader
from keepercommander.error import KeeperApiError
from keepercommander.proto import APIRequest_pb2 as pb
from keepercommander.subfolder import RootFolderNode

PASSWORD = "the  'right' password"
SALT, ROUNDS, DATA_KEY = b"s" * 16, 100_000, b"k" * 32
RECORDS = {
    "-AAAAAAAAAAAAAAAAAAAAA": {
        "title": "Mail",
        "type": "login",
        "fields": [
            {"type": "login", "value": ["me"]},
            {"type": "password", "value": ["mail password"]},
            {"type": "url", "value": ["https://mail.example.com/login"]},
            {"type": "oneTimeCode", "value": ["otpauth://totp/Mail?secret=JBSWY3DPEHPK3PXP"]},
        ],
        "custom": [{"type": "secret", "label": "hidden", "value": ["hidden value"]}],
        "notes": "a note",
    },
    "BBBBBBBBBBBBBBBBBBBBBB": {
        "title": "Plain", "type": "encryptedNotes", "custom": [],
        "fields": [{"type": "note", "value": ["a secret note"]}],
    },
}


def state(name):
    return os.path.exists(os.path.join(HERE, name))


def remember(name):
    open(os.path.join(HERE, name), "w").close()


def refused(message):
    raise KeeperApiError("refused", message)


def channel(kind, name):
    return pb.TwoFactorChannelInfo(
        channelType=kind, channel_uid=name.encode(), channelName=name, maxExpiration=pb.TWO_FA_EXP_NEVER)


class Server:
    @staticmethod
    def get_device_id(params, new_device=False):
        return b"device"

    @staticmethod
    def startLoginMessage(params, device, cloneCode=None, loginType="NORMAL"):
        if not state("approved"):
            return pb.LoginResponse(loginState=pb.DEVICE_APPROVAL_REQUIRED, encryptedLoginToken=b"t")
        if not state("trusted"):
            channels = [channel(pb.TWO_FA_CODE_TOTP, "phone"), channel(pb.TWO_FA_CT_BACKUP, "")]
            return pb.LoginResponse(loginState=pb.REQUIRES_2FA, encryptedLoginToken=b"t", channels=channels)
        return Server.resume_login(params, b"t", device)

    @staticmethod
    def resume_login(params, token, device, cloneCode=None, loginType="NORMAL", loginMethod=""):
        salt = pb.Salt(iterations=ROUNDS, salt=SALT, name="Master")
        return pb.LoginResponse(loginState=pb.REQUIRES_AUTH_HASH, encryptedLoginToken=b"t", salt=[salt])

    @staticmethod
    def requestDeviceVerificationMessage(params, device, method):
        pass

    @staticmethod
    def validateDeviceVerificationCodeMessage(params, device, code):
        if code != "123456":
            refused("Invalid code")
        remember("approved")

    @staticmethod
    def twoFactorSend2FAPushMessage(params, token, **_):
        pass

    @staticmethod
    def twoFactorValidateMessage(params, token, code, tfa_expire_in=None, **_):
        if code != "424242":
            refused("Invalid code")
        if tfa_expire_in == pb.TWO_FA_EXP_NEVER:
            remember("trusted")
        return b"t"

    @staticmethod
    def validateAuthHashMessage(params, token):
        if params.auth_verifier != crypto.derive_keyhash_v1(PASSWORD, SALT, ROUNDS):
            raise KeeperApiError("auth_failed", "Invalid email or password combination, please re-enter.")
        key = crypto.derive_keyhash_v2("data_key", PASSWORD, SALT, ROUNDS)
        return pb.LoginResponse(
            loginState=pb.LOGGED_IN, primaryUsername=params.user, accountUid=b"a" * 16,
            encryptedSessionToken=b"session", sessionTokenType=pb.NO_RESTRICTION,
            encryptedDataKeyType=pb.BY_ALTERNATE,
            encryptedDataKey=crypto.encrypt_aes_v2(DATA_KEY, key), cloneCode=b"clone")


def sync_down(params, *_, **__):
    if state("share_request"):
        params.pending_share_requests.add("other@example.com")
    for uid, record in RECORDS.items():
        params.record_cache[uid] = {
            "record_uid": uid, "revision": 1, "version": 3, "shared": False,
            "client_modified_time": 1, "record_key_unencrypted": DATA_KEY,
            "data_unencrypted": json.dumps(record).encode(),
        }
    params.root_folder = RootFolderNode()
    params.folder_cache = {"": params.root_folder}
    params.subfolder_record_cache = {"": set(RECORDS)}
    params.sync_down_token = b"token"


for name, answer in vars(Server).items():
    if isinstance(answer, staticmethod):
        setattr(loginv3.LoginV3API, name, answer)
loginv3.LoginV3Flow.populateAccountSummary = staticmethod(lambda params: None)
loader.store_config_properties = lambda params: None
for module in list(sys.modules.values()):
    if isinstance(module, types.ModuleType) and module.__name__.startswith("keepercommander"):
        if callable(getattr(module, "sync_down", None)):
            module.sync_down = sync_down


def nothing_shared(params, request, endpoint, *_, rs_type=None, **__):
    return rs_type() if rs_type else None


api.communicate_rest = nothing_shared
api.communicate = lambda *_, **__: {}

if __name__ == "__main__":
    from keepercommander.__main__ import main
    sys.argv[0] = "keeper"
    sys.exit(main())
