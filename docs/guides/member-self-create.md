# Create your own AI employee

[繁體中文](zh-TW/member-self-create.md) · [日本語](ja-JP/member-self-create.md)

Enterprise members and managers can use **Create my AI employee** (`/me/self-create`) after an administrator enables member self-creation. The entry carries a v1.87 new-feature badge. Administrators use the existing employee creation flow; Personal edition does not show this entry. Availability comes from the server, and a failed status check hides the entry.

## Create an employee

1. Choose an opened company template. Each card shows its description, skill names and disabled capabilities. Only the reviewed summary is shown.
2. Enter a display name of 1–64 characters without control characters.
3. Review the template and name. For a regular employee template, the employee belongs to you and is your responsibility. Your avatar can assign work to it; it cannot initiate assignments to other AI employees.
4. Confirm creation. On success, choose **Start chatting** or **Back to list**.

A full personal quota disables creation and keeps your own employee list visible. Delete one employee or ask the administrator to adjust your limit. A full company quota requires administrator action. The page does not list other people's employees. If no templates are opened, ask your administrator. If a template changes, reload and select it again. Rate-limited creation asks you to wait 60 minutes; an invalid name can be corrected in the name field.

The server treats the company template configured as your AI avatar as avatar creation: if you have no avatar, it creates your Personal avatar without consuming a company seat or your self-created employee quota. If you already have an avatar, creation is refused. The avatar keeps the existing avatar permissions and does not appear in the self-created employee list. All other templates still consume a company seat and count toward your quota. Only the administrator-configured avatar template qualifies; request flags cannot make an ordinary employee seat-free.

## Delete an employee

**AI employees I created** shows the name, template, creation date and status of your employees. Choose **Delete**, read the consequences, and type the exact display name to enable confirmation. Cancel or press Escape to leave the dialog before submitting.

Deletion immediately stops the employee and removes it from the available employee list. Your quota and a company seat are released. Conversations and memories remain in the system under administrator management. Deletion cannot be undone by the member.

Turning creation off does not prevent deletion of existing employees. Settings must still be readable and valid: otherwise the server refuses deletion. The dialog keeps the refusal visible; reload or contact your administrator. If an employee was already removed or changed by an administrator, reload the list. A cleanup-pending message means the employee was deleted but the administrator needs to finish cleanup.

## Protected mode

In protected mode, this page links to **Request a personal employee** in **My account → Personal employees** instead of creating directly. The server applies the protected-mode restrictions.
