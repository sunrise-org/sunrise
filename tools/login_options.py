"""The 26.4 login order for the Python login clients and the capture proxy, as `ClientLoginOptions::apply` in
crates/sunrise-protocol/src/connection/login_options.rs does it: setup_compression only stages a threshold, and an
options byte (login_finished, apply_options) turns it on once the client's answer went out as the wire was before."""

# FLAG_ENCRYPTION and FLAG_COMPRESSION in crates/sunrise-protocol/src/packets/login.rs.
FLAG_ENCRYPTION = 1
FLAG_COMPRESSION = 2


class LoginOptions:
    def __init__(self):
        self.staged = 0
        self.options = 0

    def stage_compression(self, threshold):
        """setup_compression's threshold, read as a signed or an unsigned int. A negative one compresses everything."""
        self.staged = 0 if threshold & 0x80000000 else threshold

    def announce(self, payload):
        """login_finished or apply_options arrived: its last byte holds the options that follow the client's answer."""
        if not payload:
            raise ValueError('login packet without its options byte')
        self.options = payload[-1]
        if self.options & FLAG_ENCRYPTION:
            raise ValueError('the server turns encryption on, which this tool cannot read: use an offline-mode server')

    def answered(self, threshold):
        """The threshold after the client's answer (login_acknowledged, options_applied), given the one it went out with."""
        options, self.options = self.options, 0
        return self.staged if options & FLAG_COMPRESSION else threshold
