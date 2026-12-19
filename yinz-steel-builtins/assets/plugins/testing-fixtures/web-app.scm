;; The public standard agent app with no customization, as a custom web plugin installs it.
;; web-app.test.scm and the Rust renderer parity tests run it.
(define (load configuration) (yinz-web-agent-app configuration))
