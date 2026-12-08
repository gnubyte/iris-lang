# A small native Windows desktop app (WinForms) used as the target of the desktop
# automation example. It knows nothing about Iris. On "Submit" it validates the form
# and, if valid, writes what it received to the file given as -Out: the ground truth
# that the Iris checks compare against.
param([Parameter(Mandatory = $true)][string]$Out)
Add-Type -AssemblyName System.Windows.Forms
Add-Type -AssemblyName System.Drawing
[System.Windows.Forms.Application]::EnableVisualStyles()

$form = New-Object System.Windows.Forms.Form
$form.Text = "Expense claim"
$form.Name = "expense_form"
$form.ClientSize = New-Object System.Drawing.Size(380, 330)
$form.StartPosition = "CenterScreen"
$form.FormBorderStyle = "FixedDialog"
$form.MaximizeBox = $false

function Add-Label($text, $y) {
    $l = New-Object System.Windows.Forms.Label
    $l.Text = $text
    $l.Location = New-Object System.Drawing.Point(20, $y)
    $l.Size = New-Object System.Drawing.Size(340, 18)
    $form.Controls.Add($l)
    $l
}

Add-Label "Employee" 15 | Out-Null
$employee = New-Object System.Windows.Forms.TextBox
$employee.Name = "employee"; $employee.AccessibleName = "Employee"
$employee.Location = New-Object System.Drawing.Point(20, 35); $employee.Size = New-Object System.Drawing.Size(340, 24)
$form.Controls.Add($employee)

Add-Label "Amount (USD)" 68 | Out-Null
$amount = New-Object System.Windows.Forms.TextBox
$amount.Name = "amount"; $amount.AccessibleName = "Amount (USD)"
$amount.Location = New-Object System.Drawing.Point(20, 88); $amount.Size = New-Object System.Drawing.Size(340, 24)
$form.Controls.Add($amount)

Add-Label "Category" 121 | Out-Null
$category = New-Object System.Windows.Forms.ComboBox
$category.Name = "category"; $category.AccessibleName = "Category"
$category.DropDownStyle = "DropDownList"
[void]$category.Items.AddRange(@("Travel", "Meals", "Software", "Other"))
$category.Location = New-Object System.Drawing.Point(20, 141); $category.Size = New-Object System.Drawing.Size(340, 24)
$form.Controls.Add($category)

$approval = New-Object System.Windows.Forms.CheckBox
$approval.Name = "approval"; $approval.FlatStyle = "System";$approval.Text = "Manager approval attached (required over 100 USD)"
$approval.Location = New-Object System.Drawing.Point(20, 180); $approval.Size = New-Object System.Drawing.Size(340, 24)
$form.Controls.Add($approval)

$submit = New-Object System.Windows.Forms.Button
$submit.Name = "submit"; $submit.Text = "Submit"
$submit.Location = New-Object System.Drawing.Point(20, 220); $submit.Size = New-Object System.Drawing.Size(100, 30)
$form.Controls.Add($submit)

$status = Add-Label "Fill in the claim and press Submit." 270
$status.Name = "status"

$submit.Add_Click({
    $value = 0.0
    $okNumber = [double]::TryParse($amount.Text, [System.Globalization.NumberStyles]::Float, [System.Globalization.CultureInfo]::InvariantCulture, [ref]$value)
    if ($employee.Text.Trim() -eq "") { $status.Text = "Error: employee is required"; return }
    if (-not $okNumber -or $value -le 0) { $status.Text = "Error: amount must be a positive number"; return }
    if ($category.SelectedIndex -lt 0) { $status.Text = "Error: choose a category"; return }
    if ($value -gt 100 -and -not $approval.Checked) { $status.Text = "Error: manager approval is required over 100 USD"; return }
    $record = [ordered]@{
        employee = $employee.Text
        amount   = $value.ToString("0.00", [System.Globalization.CultureInfo]::InvariantCulture)
        category = [string]$category.SelectedItem
        approval = if ($approval.Checked) { "yes" } else { "no" }
    }
    [System.IO.File]::WriteAllText($Out, ($record | ConvertTo-Json -Compress))
    $status.Text = "Saved claim for " + $employee.Text
})

[System.Windows.Forms.Application]::Run($form)
