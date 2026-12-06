;;; Cut and paste for the composer.
;;;
;;; intron already binds ^U/^K/^Y in Rust, and a Scheme key binding takes
;;; precedence over the built-in one. This plugin is the Scheme spelling of the
;;; same behaviour: the actions go through the controller, so the kill ring and
;;; the system clipboard are shared with the native bindings.

(define-plugin
  "cut-paste"
  "Cut and paste with C-u, C-k and C-y in the composer"
  (register-key! "C-u"
    (lambda ()
      (composer/kill-line-start!)
      #f))
  (register-key! "C-k"
    (lambda ()
      (composer/kill-line-end!)
      #f))
  (register-key! "C-y"
    (lambda ()
      (composer/yank!)
      #f))
  #f)
