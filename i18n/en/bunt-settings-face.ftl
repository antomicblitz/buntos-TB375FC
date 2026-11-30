# SPDX-FileCopyrightText: 2026 buntOS contributors
# SPDX-License-Identifier: GPL-3.0-or-later

# Face recognition in Users & Groups (settings/src/pages/face.rs, DESIGN-SPEC chapter 17)
face-heading = Face Recognition
face-count-base = Main appearance
face-count = Main appearance and { $count } alternate
face-footnote = Face photos are never saved. Only features taken from your face are kept, in a protected place on this device. Your password is required after you turn on or restart, when it has not been used for 48 hours, and after five failed tries. An ordinary camera can be fooled by a photo, so face recognition is less secure than your password.
face-not-enrolled = No face is set up
face-not-enrolled-description = Set up your face to unlock the screen by looking at the camera.
face-enroll = Set Up Face…
face-base = Main appearance
face-extra = Alternate { $index }
face-date = { $month }/{ $day }
face-remove-appearance = Remove { $name }
face-add = Add Alternate Appearance
face-add-remaining = { $count } more allowed
face-add-full = You can have up to 3 alternate appearances
face-use-for = Use face recognition for:
face-use-unlock = Unlocking the screen
face-use-sudo = sudo in Terminal
face-use-sudo-description = Look at the camera instead of typing your password for sudo
face-use-admin = Administrator authentication
face-use-admin-description = Administration in System Settings and app installs. When on, every administrator task can be approved with your face
face-test-row = Test Face Recognition
face-test-row-description = Try your enrolled face once and see the result
face-test-button = Test…
face-data-row = Face data
face-data-row-description = Removes the main and alternate appearances
face-delete-all = Remove All…

# Unavailable and the test backend
face-unavailable-title = Face recognition is unavailable
face-unavailable-service = Could not connect to the face service.
face-unavailable-camera = No camera for face recognition was found on this device.
face-unavailable-engine = The face recognition engine is not installed.
face-unavailable-engine-error = The face recognition engine could not check the camera. Try again in a moment.
face-unavailable-other = The face service says it cannot be used right now.
face-fake-title = Test face recognition
face-fake-description = This is the virtual machine test backend. It does not turn on a camera and returns scripted results.
face-error = Could not change face recognition settings: { $error }

# Shared sheet text
face-cancel = Cancel
face-continue = Continue
face-start = Start
face-done = Done
face-password = Password
face-password-needed = Enter your login password to continue.
face-password-wrong = The password is incorrect.
face-error-busy = The camera is in use elsewhere. Try again in a moment.
face-camera-on = Camera on · Frames are not saved

# Removing
face-delete-title = Remove all face data?
face-delete-all-description = Removes the main appearance and { $count } alternate.
face-delete-base-description = Removes the main appearance.
face-delete-one-title = Remove this appearance?
face-delete-one-description = Removes the face data of { $name }.
face-delete-confirm = Remove
face-deleted = Face data removed

# Setting up
face-enroll-title = Set Up Face Recognition
face-enroll-alt-title = Add Alternate Appearance ({ $slot }/3)
face-enroll-intro = Set up your face so you can unlock the screen by looking at the camera.
face-enroll-alt-intro = Add an alternate appearance so you are still recognized when you look very different, such as with glasses, a hat or makeup. You can have up to 3 alternate appearances.
face-enroll-step1 = Fit your face in the circle and look straight ahead
face-enroll-step2 = Slowly move your head to fill the circle
face-enroll-step3 = One more turn and you are done
face-enroll-privacy = The camera is on while you set up. Face photos are never saved.
face-ring = Head movement progress
face-hint-start = Fit your face in the circle
face-hint-ok = Good. Hold still
face-hint-ok-sub = Your face is in the circle
face-hint-no-face = No face found
face-hint-no-face-sub = Fit your face in the circle in front of the camera
face-hint-closer = Move a little closer
face-hint-closer-sub = Let your face fill the circle
face-hint-farther = Move back a little
face-hint-farther-sub = Keep your whole face inside the circle
face-hint-dark = Your face is too dark
face-hint-dark-sub = Move somewhere brighter or turn on a light
face-hint-multiple = Only one person should be visible
face-hint-multiple-sub = Keep other people out of the camera's view
face-front = Look straight ahead
face-front-sub = Look directly at the camera
face-turn = Slowly move your head to fill the circle
face-turn-again = Slowly move your head once more
face-turn-now = Now { $direction } · Follow the green dot
face-direction-left = left
face-direction-up = up
face-direction-right = right
face-direction-down = down
face-first-done = First scan complete
face-first-done-sub = Now slowly move your head once more
face-enroll-done-title = Face recognition is set up
face-enroll-done = To unlock the screen, look at the camera. For times you look very different, you can add up to 3 alternate appearances in Users & Groups.
face-enroll-alt-done-title = Alternate appearance added
face-enroll-alt-done = You can now unlock with this appearance too. Remove alternate appearances in Users & Groups.
face-enroll-failed-title = Could not set up your face
face-enroll-failed = Try again somewhere bright, looking at the camera.

# Test
face-test-title = Test Face Recognition
face-test-look = Look at the camera
face-test-comparing = Comparing with your enrolled appearances
face-test-match = Recognized
face-test-match-base = Matched the main appearance · { $seconds } s
face-test-match-extra = Matched alternate { $index } · { $seconds } s
face-test-no-match = Not recognized
face-test-no-match-detail = Try again somewhere bright, or add an alternate appearance in Users & Groups
face-test-dark = Your face is too dark
face-test-retry = Test Again
